import AppKit
import SpookyDomain
import SwiftUI

// MARK: - Layout

extension RepositoryWindowController {
    /// 仓库视图外层分栏的 autosave 名称。
    static let repositorySplitName = "Spooky.Repository"

    /// 仓库管理分栏的 autosave 名称。
    private static let managerSplitName = "Spooky.Repositories"

    /// 极窄版式里上下排列的分栏 autosave 名称的后缀：保存的是高度，与常规版式的宽度分开。
    private static let narrowSplitSuffix = ".Narrow"

    /// 还没有记下宽度时，仓库管理侧边栏的宽度。
    private static let managerSidebarWidth: CGFloat = 260

    /// 现在该用的版式：按 View › Window Layout 的选择与内容区的宽度取。
    var fittingLayout: RepositoryWindowLayout {
        .fitting(
            contentWidth: window?.contentView?.frame.width ?? Self.defaultContentSize.width,
            mode: .current
        )
    }

    /// 窗口现在排成的是不是极窄版式；丢失页与克隆进度页不分版式。
    var showsNarrowLayout: Bool {
        layout == .narrow && (overlayContent != nil || showsManager)
    }

    /// 常规版式里外层分栏与当前内层分栏首栏的宽度，键是分栏的 autosave 名称；已收起的首栏不记入。
    private var currentSplitWidths: [String: CGFloat] {
        var widths: [String: CGFloat] = [:]

        for split in [outerSplit, innerSplit] {
            // 已收起的首栏宽度为 0，不能当作定下的宽度保存
            guard
                let split,
                let name = split.splitView.autosaveName,
                let first = split.splitViewItems.first,
                !first.isCollapsed
            else {
                continue
            }

            widths[name] = first.viewController.view.frame.width
        }

        return widths
    }

    /// NSSplitView 按 autosave 名称保存各栏位置的偏好键。
    static func splitFramesKey(_ name: String) -> String {
        "NSSplitView Subview Frames " + name
    }

    /// 主视图里列表与详情的分栏：常规版式左右排列，极窄版式上下排列，两种版式按各自的名称保存尺寸。
    ///
    /// - Parameter name: 常规版式里分栏的 autosave 名称。
    func makeInnerSplit(name: String) -> NSSplitViewController {
        let split = NSSplitViewController()
        split.splitView.isVertical = layout == .regular
        split.splitView.dividerStyle = .thin
        Self.setAutosaveName(innerSplitName(name), of: split)
        return split
    }

    /// 内层分栏在当前版式下的 autosave 名称：极窄版式带后缀，与常规版式的宽度分开保存。
    ///
    /// - Parameter name: 常规版式里分栏的 autosave 名称。
    func innerSplitName(_ name: String) -> String {
        layout == .regular ? name : name + Self.narrowSplitSuffix
    }

    /// 内层分栏里列表一栏的最小尺寸：常规版式是给定的最小宽度，极窄版式是上面一栏的最小高度。
    ///
    /// - Parameter regularWidth: 常规版式里列表的最小宽度。
    func listMinimumThickness(_ regularWidth: CGFloat) -> CGFloat {
        layout == .regular ? regularWidth : RepositoryWindowLayout.narrowListMinimumHeight
    }

    /// 悬浮侧边栏的仓库视图：极窄版式带顶部导航，常规版式的主视图占满内容区。
    ///
    /// - Parameter detail: 当前主视图。
    func installOverlayContent(sidebar: NSViewController, detail: NSViewController) {
        outerSplit = nil

        if
            let overlayContent,
            window?.contentViewController === overlayContent,
            (overlayContent.navigation != nil) == (layout == .narrow)
        {
            overlayContent.replaceDetail(with: detail)
            window?.contentView?.layoutSubtreeIfNeeded()
            return
        }

        let navigation: NSViewController? = layout == .narrow
            ? NSHostingController(rootView: CompactNavigationBar(
                session: session,
                state: compactNavigation,
                toggleSidebar: { [weak self] in
                    guard let self else {
                        return
                    }

                    setCompactSidebarShown(!compactNavigation.showsSidebar)
                },
                show: { [weak self] in self?.showCompactView($0) }
            ))
            : nil

        detachRepositorySidebar()

        let content = RepositoryOverlayViewController(
            navigation: navigation,
            sidebar: sidebar,
            detail: detail
        )
        content.onDismissSidebar = { [weak self] in self?.setCompactSidebarShown(false) }
        content.fallbackResponder = { [weak self] in self?.sidebarToggleView }
        overlayContent = content
        install(content)

        // 键盘焦点先落在内容的根视图上，提交信息框不因为换版式或打开仓库进入编辑
        window?.initialFirstResponder = content.view
        window?.makeFirstResponder(content.view)
    }

    /// 仓库管理按现在该用的版式装入窗口：常规版式里书签列表是左边的侧边栏，极窄版式里书签列表在上、详情在下。
    ///
    /// - Parameters:
    ///   - sidebar: 书签列表。
    ///   - detail: 详情区。
    func installManager(sidebar: NSViewController, detail: NSViewController) {
        layout = fittingLayout

        // 常规版式沿用左右分栏，书签列表是带侧边栏材质的一栏
        guard layout == .narrow else {
            installOuterSplit(
                sidebar: sidebar,
                detail: detail,
                name: Self.managerSplitName,
                sidebarWidth: Self.managerSidebarWidth
            )
            return
        }

        // 极窄版式另建上下排列的分栏，分隔线的位置记在自己的名称下
        let name = Self.managerSplitName + Self.narrowSplitSuffix
        let split = NSSplitViewController()
        split.splitView.isVertical = false
        split.splitView.dividerStyle = .thin
        Self.setAutosaveName(name, of: split)

        // 书签列表不可折叠；窗口变矮时先压详情，变高时多出的高度也给详情
        let listItem = NSSplitViewItem(viewController: sidebar)
        listItem.minimumThickness = RepositoryWindowLayout.narrowManagerListMinimumHeight
        listItem.holdingPriority = .init(485)
        listItem.canCollapse = false

        let detailItem = NSSplitViewItem(viewController: detail)
        detailItem.holdingPriority = .init(480)

        split.addSplitViewItem(listItem)
        split.addSplitViewItem(detailItem)

        // 内容区的最小宽度与极窄版式的仓库视图相同
        split.view.widthAnchor
            .constraint(greaterThanOrEqualToConstant: RepositoryWindowLayout.narrowMinimumWidth)
            .isActive = true

        outerSplit = split
        overlayContent = nil
        install(split)

        // 首次使用或恢复失败后列表与详情各占一半的高度，此后交给 NSSplitView 的 autosave 恢复
        if UserDefaults.standard.object(forKey: Self.splitFramesKey(name)) == nil {
            split.splitView.setPosition(split.splitView.bounds.height / 2, ofDividerAt: 0)
        }
    }

    /// 把内容换进窗口。
    ///
    /// - Parameter content: 换入的窗口内容。
    func install(_ content: NSViewController) {
        // 换入的内容先取当前内容尺寸：AppKit 会把窗口缩放到新视图的尺寸，缩小的窗口还会改写分栏的宽度记录。
        if let size = window?.contentView?.frame.size {
            content.view.setFrameSize(size)
        }

        // 盖在主视图上的侧边栏随换下的内容一起收起
        compactNavigation.showsSidebar = false
        window?.contentViewController = content
        window?.contentView?.layoutSubtreeIfNeeded()
    }

    /// 观察分隔线的移动，记下常规版式里各分栏首栏定下的宽度。
    func observeSplitDividers() {
        NotificationCenter.default.addObserver(
            self,
            selector: #selector(splitViewDidResize(_:)),
            name: NSSplitView.didResizeSubviewsNotification,
            object: nil
        )
    }

    /// 显示或收起盖在主视图上的侧边栏，并同步显隐按钮。
    ///
    /// - Parameter shown: 是否显示。
    func setCompactSidebarShown(_ shown: Bool) {
        compactNavigation.showsSidebar = shown
        overlayContent?.showsSidebar = shown
        updateSidebarToggle()
    }

    /// 换下常规版式的容器前保留定下的宽度，隐藏侧边栏也保留它最近一次的固定宽度。
    func rememberRegularSplitWidths() {
        guard layout == .regular, hasRepositoryContent else {
            return
        }

        let displayed = currentSplitWidths
        let remembered = settledSplitWidths.filter {
            displayed[$0.key] != nil || $0.key == Self.repositorySplitName
        }
        regularSplitWidths.merge(remembered) { existing, _ in existing }
    }

    /// 常规版式的分栏装入窗口之后：进入极窄版式时记过宽度的放回，其余的以现在的宽度为定下的宽度。
    func settleRegularSplitWidths() {
        guard layout == .regular else {
            return
        }

        applyRegularSplitWidths()

        for (name, width) in currentSplitWidths where regularSplitWidths[name] == nil {
            settledSplitWidths[name] = width
        }
    }

    /// 该用的版式与现在排成的不同时，重排仓库管理或仓库视图；丢失页与克隆进度页不分版式。
    ///
    /// - Returns: 是否重排过。
    @discardableResult
    func refitLayout() -> Bool {
        guard fittingLayout != layout, showsManager || session.repository != nil else {
            return false
        }

        // 仓库管理换分栏的方向，仓库视图按新版式重建容器
        if showsManager {
            rearrangeManager()
        } else {
            configureRepositoryView()
        }

        return true
    }

    /// 窗口的宽度越过极窄版式的界线时换版式；常规版式的仓库视图随着窗口变宽，继续放回进入极窄版式时记下的分栏宽度。
    func windowDidResize(_: Notification) {
        let didRefit = refitLayout()

        guard !showsManager, session.repository != nil else {
            return
        }

        if didRefit {
            window?.contentView?.layoutSubtreeIfNeeded()
        }

        applyRegularSplitWidths()
        window?.contentView?.layoutSubtreeIfNeeded()
        updateToolbarItems()
    }

    /// View › Window Layout 的三项：记下取版式的方式，所有仓库窗口一起按它重排。
    @objc
    func setLayoutMode(_ sender: NSMenuItem) {
        UserDefaults.standard.set(sender.tag, forKey: RepositoryWindowLayoutMode.key)

        // 发起的窗口先生效，再同步其它仓库窗口
        refitLayout()

        for controller in coordinator?.windows ?? [] where controller !== self {
            controller.refitLayout()
        }
    }

    /// 显示或隐藏当前仓库窗口的侧边栏：固定模式收起或展开外层侧边栏，悬浮模式与极窄版式显示或收起浮层侧边栏。
    ///
    /// - Parameter shown: 是否显示侧边栏。
    func setSidebarShown(_ shown: Bool) {
        guard !showsManager, session.repository != nil, hasRepositoryContent else {
            return
        }

        // 悬浮模式与极窄版式没有外层分栏，切换覆盖在主视图上的侧边栏
        if overlayContent != nil {
            guard isSidebarShown != shown else {
                return
            }

            setCompactSidebarShown(shown)
            return
        }

        guard let item = outerSplit?.splitViewItems.first, item.isCollapsed == shown else {
            return
        }

        let focusedView = currentFocusedView

        // 固定侧边栏收起时，若焦点还在侧边栏内部则提前让出，避免视图隐藏后 AppKit 沿 key view 环推入工具栏搜索框
        if !shown, let sidebarView = item.viewController.viewIfLoaded {
            if let focusedView, focusedView.isDescendant(of: sidebarView) {
                let detailView = outerSplit?.splitViewItems.last?.viewController.view
                if let responder = detailView.flatMap(firstTableView(in:)) {
                    window?.makeFirstResponder(responder)
                } else if let responder = window?.contentView, responder.acceptsFirstResponder {
                    window?.makeFirstResponder(responder)
                }
            }
        }

        if shown {
            expandRegularSidebar(item, restoring: focusedView)
        } else {
            item.isCollapsed = true
        }

        regularSidebarShown = isSidebarShown
        settleRegularSplitWidths()
        updateToolbarItems()
    }

    /// View › Hide / Show Sidebar（⌃⌘S）：常规版式收起或展开外层侧边栏，极窄版式显示或收起盖在主视图上的侧边栏。
    @objc
    func toggleSidebarVisibility() {
        setSidebarShown(!isSidebarShown)
    }

    /// View › Window Layout 与侧边栏显示开关的可用性，并同步勾选状态与菜单标题；动作不属于本组时为 nil。
    func layoutAvailability(of item: any NSValidatedUserInterfaceItem) -> Bool? {
        switch item.action {
        case #selector(setLayoutMode(_:)):
            // 标签是取版式方式的原始值，与偏好里记下的相同的那一项打勾
            if let item = item as? NSMenuItem {
                item.state = item.tag == RepositoryWindowLayoutMode.current.rawValue ? .on : .off
            }

            return true

        case #selector(toggleSidebarVisibility):
            // 仓库管理与未打开仓库时不可收起侧边栏，标题还原为默认的隐藏文案
            guard !showsManager, session.repository != nil else {
                (item as? NSMenuItem)?.title = AppLocalization.text("menu.hideSidebar")
                return false
            }

            // 按当前版式判断侧边栏是否可见，切换菜单标题
            (item as? NSMenuItem)?.title = AppLocalization.text(
                isSidebarShown ? "menu.hideSidebar" : "menu.showSidebar"
            )

            return true

        default:
            return nil
        }
    }
}

// MARK: - Private

extension RepositoryWindowController {
    /// 窗口当前拥有焦点的视图；若第一响应者是字段编辑器，则取它正在编辑的控件。
    private var currentFocusedView: NSView? {
        if let editor = window?.firstResponder as? NSTextView, editor.isFieldEditor {
            return editor.delegate as? NSView
        }

        return window?.firstResponder as? NSView
    }

    /// 仓库管理换版式：沿用同一份书签列表与详情区，选中、展开与读到的仓库概况都留着。
    private func rearrangeManager() {
        guard let split = outerSplit, split.splitViewItems.count == 2 else {
            return
        }

        // 换下的分栏不再保存：各栏取走之后，它会把名下记着的分隔线位置写成空记录
        split.splitView.autosaveName = nil

        // 列表与详情先从换下的分栏里取出，再装进新的分栏
        let controllers = split.splitViewItems.map(\.viewController)
        split.splitViewItems.forEach(split.removeSplitViewItem)

        installManager(sidebar: controllers[0], detail: controllers[1])

        // 侧边栏分隔符与各项的可见优先级随版式变
        updateToolbarItems()
    }

    /// 视图导航切换视图，与侧边栏 Workspace 分组的行、⌘1 至 ⌘6 使用相同状态。
    private func showCompactView(_ view: RepositoryView) {
        switch view {
        case .workingCopy:
            showWorkingCopy()

        case .history:
            showHistory()

        case .stashes:
            showStashes()

        case .pullRequests:
            showPullRequests()

        case .branchesReview:
            showBranchesReview()

        case .reflog:
            showReflog()

        case .settings:
            showRepositorySettings()

        default:
            break
        }
    }

    /// 常规版式里把进入极窄版式时记下的宽度放回正在显示的分栏；窗口不够宽时分栏按各栏的最小宽度收住，
    /// 留着记下的宽度，等窗口变宽再放，放到位后不再记着。已收起的首栏跳过，避免把侧边栏误展开。
    private func applyRegularSplitWidths() {
        guard layout == .regular, !regularSplitWidths.isEmpty else {
            return
        }

        isArrangingSplits = true
        defer { isArrangingSplits = false }

        // 外层先放回，内层再按放回后的详情宽度定位
        for split in [outerSplit, innerSplit] {
            // 已收起的首栏不能 setPosition，避免误把它展开
            guard
                let split,
                let name = split.splitView.autosaveName,
                let width = regularSplitWidths[name],
                let first = split.splitViewItems.first,
                !first.isCollapsed
            else {
                continue
            }

            window?.contentView?.layoutSubtreeIfNeeded()
            split.splitView.setPosition(width, ofDividerAt: 0)
            split.splitView.layoutSubtreeIfNeeded()

            if abs(first.viewController.view.frame.width - width) < 0.5 {
                regularSplitWidths[name] = nil
            }
        }
    }

    /// 常规版式里分隔线被移动后，所在分栏首栏现在的宽度就是定下的宽度，进入极窄版式时记下的不再放回。
    ///
    /// 窗口缩放带来的分栏变化不带分隔线的序号，不算在内。
    @objc
    private func splitViewDidResize(_ notification: Notification) {
        guard let splitView = notification.object as? NSSplitView else {
            return
        }

        if
            layout == .regular,
            !showsManager,
            !isArrangingSplits,
            splitView === outerSplit?.splitView || splitView === innerSplit?.splitView,
            let item = window?.toolbar?.items.first(where: { $0.itemIdentifier == RepositoryToolbar.detailSeparator })
        {
            updateDetailSeparator(item)
        }

        guard
            layout == .regular, !showsManager, !isArrangingSplits,
            notification.userInfo?["NSSplitViewDividerIndex"] != nil
        else {
            return
        }

        for split in [outerSplit, innerSplit] {
            // 收起侧边栏也会触发分隔线通知，跳过已收起的首栏以保留收起前的宽度
            guard
                let split,
                split.splitView === splitView,
                let name = splitView.autosaveName,
                let first = split.splitViewItems.first,
                !first.isCollapsed
            else {
                continue
            }

            settledSplitWidths[name] = first.viewController.view.frame.width
            regularSplitWidths[name] = nil
        }
    }

    /// 展开固定侧边栏，并重建双栏主视图的内层分栏容器以清除收起期间残留的标题栏拆分背景。
    ///
    /// - Parameter sidebarItem: 外层分栏的侧边栏项。
    private func expandRegularSidebar(_ sidebarItem: NSSplitViewItem, restoring responder: NSView?) {
        // 换下内层分栏前先隐藏跟随分隔符，避免 macOS 27.3 在 KVO 期间移除仍挂起登记的观察
        window?.toolbar?.items
            .first { $0.itemIdentifier == RepositoryToolbar.detailSeparator }?
            .isHidden = true

        isArrangingSplits = true
        defer { isArrangingSplits = false }

        sidebarItem.isCollapsed = false

        guard
            let outer = outerSplit,
            outer.splitViewItems.count == 2,
            let oldInner = innerSplit
        else {
            return
        }

        window?.contentView?.layoutSubtreeIfNeeded()

        let oldDetail = outer.splitViewItems[1]
        let savedName = oldInner.splitView.autosaveName
        let sidebarWidth = sidebarItem.viewController.view.frame.width
        let width = oldInner.splitViewItems.first?.viewController.view.frame.width ?? 0

        // 换下的分栏不再保存：各栏取走之后，它会把名下记着的分隔线位置写成空记录
        oldInner.splitView.autosaveName = nil

        let items = oldInner.splitViewItems
        items.forEach(oldInner.removeSplitViewItem)
        outer.removeSplitViewItem(oldDetail)

        let freshInner = NSSplitViewController()
        freshInner.splitView.isVertical = oldInner.splitView.isVertical
        freshInner.splitView.dividerStyle = oldInner.splitView.dividerStyle

        if let savedName {
            Self.setAutosaveName(savedName, of: freshInner)
        }

        items.forEach(freshInner.addSplitViewItem)

        if workingCopySplit === oldInner {
            workingCopySplit = freshInner
        }

        if historySplit === oldInner {
            historySplit = freshInner
        }

        let freshDetail = NSSplitViewItem(viewController: freshInner)
        freshDetail.holdingPriority = oldDetail.holdingPriority
        freshDetail.titlebarSeparatorStyle = oldDetail.titlebarSeparatorStyle
        outer.addSplitViewItem(freshDetail)
        window?.contentView?.layoutSubtreeIfNeeded()

        if sidebarWidth > 0 {
            outer.splitView.setPosition(sidebarWidth, ofDividerAt: 0)
        }

        if width > 0 {
            freshInner.splitView.setPosition(width, ofDividerAt: 0)
        }

        if let responder, responder.window === window, !responder.isHiddenOrHasHiddenAncestor {
            window?.makeFirstResponder(responder)
        }
    }

    /// 在主内容里找列表作为稳定焦点目标，避免选中搜索框等输入控件。
    private func firstTableView(in view: NSView) -> NSTableView? {
        if let table = view as? NSTableView, table.acceptsFirstResponder {
            return table
        }

        for subview in view.subviews {
            if let responder = firstTableView(in: subview) {
                return responder
            }
        }

        return nil
    }
}
