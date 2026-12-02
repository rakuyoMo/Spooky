import Foundation
import SpookyDomain
import SpookyMacAdapters

// MARK: - HistoryGrouping

/// 按提交人日期把历史列表分组的方式，原始值就是偏好里保存的值。
enum HistoryGrouping: Int, CaseIterable {
    /// 不分组。
    case ungrouped = 0

    /// 每天一组。
    case day = 1

    /// 每周一组。
    case week = 2

    /// 每月一组。
    case month = 3

    /// 包含该日期的那一组的起点；不分组时为 nil。
    func start(of date: Date, in calendar: Calendar) -> Date? {
        switch self {
        case .ungrouped: nil
        case .day: calendar.startOfDay(for: date)
        case .week: calendar.dateInterval(of: .weekOfYear, for: date)?.start
        case .month: calendar.dateInterval(of: .month, for: date)?.start
        }
    }
}

// MARK: - HistoryViewSettings

/// 历史的视图设置：提交图、只看第一父、排序、日期分组与行高，所有窗口共用一份偏好。
///
/// 显示提交图时总按拓扑序排列，Topo Order 一项在菜单里勾选并灰掉；分组只在按日期排序时生效。
struct HistoryViewSettings: Equatable {
    /// 显示提交图的偏好键。
    static let showGraphKey = "historyShowGraph"

    /// 小号行的偏好键。
    static let smallRowsKey = "historySmallRows"

    /// 只显示第一父提交的偏好键。
    static let firstParentKey = "historyShowFirstParentOnly"

    /// 按拓扑序排序的偏好键。
    static let topoOrderKey = "historySortByTopoOrder"

    /// 按日期排序的偏好键。
    static let dateOrderKey = "historySortByDate"

    /// 日期分组方式的偏好键。
    static let groupingKey = "historyGrouping"

    /// 是否显示提交图。
    let showsGraph: Bool

    /// 实际是否按小号行显示：只在显示提交图时生效，隐藏图时按中号行显示，保存的行高不变。
    let usesSmallRows: Bool

    /// 合并提交只沿第一父向前。
    let showsFirstParentOnly: Bool

    /// 是否按拓扑序排列；显示提交图时总是。
    let sortsByTopoOrder: Bool

    /// 是否按日期排列。
    let sortsByDate: Bool

    /// 菜单里勾选的日期分组；没有保存过时按月。
    let selectedGrouping: HistoryGrouping

    /// 生效的日期分组；不按日期排序时不分组。
    let grouping: HistoryGrouping

    /// 交给 Git 的排序：两项都勾选时以日期为准，都不勾选时用 Git 默认的顺序。
    var order: HistoryQuery.Order {
        if sortsByDate {
            return .date
        }

        return sortsByTopoOrder ? .topological : .default
    }

    /// 从持久化端口读取视图设置。
    ///
    /// 没有保存过的项取默认值：显示提交图、按日期排序、按月分组；保存过的值总是优先。
    init(persistence: any PersistencePort) {
        showsGraph = persistence.bool(forKey: Self.showGraphKey) ?? true
        usesSmallRows = showsGraph && (persistence.bool(forKey: Self.smallRowsKey) ?? false)
        showsFirstParentOnly = persistence.bool(forKey: Self.firstParentKey) ?? false
        sortsByTopoOrder = showsGraph || (persistence.bool(forKey: Self.topoOrderKey) ?? false)
        sortsByDate = persistence.bool(forKey: Self.dateOrderKey) ?? true

        let stored = persistence.integer(forKey: Self.groupingKey).flatMap(HistoryGrouping.init(rawValue:))
        selectedGrouping = stored ?? .month
        grouping = sortsByDate ? selectedGrouping : .ungrouped
    }

    /// 按当前设置与搜索条件组成历史查询。
    func query(conditions: [HistorySearchCondition]) -> HistoryQuery {
        HistoryQuery(order: order, firstParentOnly: showsFirstParentOnly, conditions: conditions)
    }
}
