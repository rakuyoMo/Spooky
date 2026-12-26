import AppKit

// MARK: - History View Settings

extension RepositoryWindowController {
    /// 只显示第一父提交的开关，所有窗口共用。
    @objc
    func toggleFirstParentOnly() {
        session.engine.appSettings.historyShowFirstParentOnly.toggle()
    }

    /// 按拓扑序排序的开关；显示提交图时总按拓扑序，菜单项灰掉。
    @objc
    func toggleSortByTopoOrder() {
        session.engine.appSettings.historySortByTopoOrder.toggle()
    }

    /// 按日期排序的开关；关掉后日期分组随之失效。没有保存过时从默认的已勾选翻转。
    @objc
    func toggleSortByDate() {
        session.engine.appSettings.historySortByDate.toggle()
    }

    /// 选择日期分组方式，菜单项的 tag 是分组的原始值。
    @objc
    func selectHistoryGrouping(_ sender: NSMenuItem) {
        session.engine.appSettings.historyGroupingRaw = sender.tag
    }

    /// 视图设置菜单各项的勾选与可用状态；动作不属于本组时为 nil。
    ///
    /// 这些是全局的显示偏好，窗口显示仓库时在任何视图里都能改，回到历史时生效。
    func historyViewSettingsAvailability(of item: any NSValidatedUserInterfaceItem) -> Bool? {
        let settings = HistoryViewSettings(persistence: session.engine.persistence)
        let repositoryView = !showsManager && session.repository != nil
        let menuItem = item as? NSMenuItem

        switch item.action {
        case #selector(toggleFirstParentOnly):
            menuItem?.state = settings.showsFirstParentOnly ? .on : .off
            return repositoryView

        case #selector(toggleSortByTopoOrder):
            menuItem?.state = settings.sortsByTopoOrder ? .on : .off
            return repositoryView && !settings.showsGraph

        case #selector(toggleSortByDate):
            menuItem?.state = settings.sortsByDate ? .on : .off
            return repositoryView

        case #selector(selectHistoryGrouping(_:)):
            menuItem?.state = menuItem?.tag == settings.selectedGrouping.rawValue ? .on : .off
            return repositoryView && settings.sortsByDate

        default:
            return nil
        }
    }
}
