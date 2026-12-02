import Foundation
import SpookyDomain
import SpookyMacAdapters
import SwiftUI

// MARK: - RepositoryHistoryState + Presentation

extension RepositoryHistoryState {
    /// 历史表头当前引用，没有选择时展示全部引用语义。
    var title: String {
        if selectedReferences.count > 1 {
            return snapshot?.references
                .filter { selectedReferences.contains($0.id) }
                .map(\.name)
                .joined(separator: ", ") ?? ""
        }

        return snapshot?.references.first { $0.id == selectedReference }?.name
            ?? (selectedReference == "HEAD" ? (branch?.head ?? "HEAD") : AppLocalization.text("history.all"))
    }

    /// 回到的提交在当前历史里找不到的本地化提示；清空时同步清除核心查找失败记录。
    var lookupFailure: String? {
        get {
            lookupNotFoundShortID.map { AppLocalization.text("history.reveal.notFound", $0) }
        }
        set {
            if newValue == nil {
                lookupNotFoundShortID = nil
            }
        }
    }
}

// MARK: - HistoryBaseComparison + Presentation

extension HistoryBaseComparison {
    /// 落后徽标的悬停提示：分支落后基准多少个提交，按单复数取文案。
    ///
    /// - Parameter behind: 落后的提交数。
    func behindHelp(_ behind: Int) -> String {
        behind == 1
            ? AppLocalization.text("history.behindBase.one", branch.name, base.name)
            : AppLocalization.text("history.behindBase", branch.name, behind, base.name)
    }
}

// MARK: - HistorySearchSuggestions + Presentation

extension HistorySearchSuggestions {
    /// 整段输入可识别为日期时的 Since Dates 建议，排在其它建议之前；不是日期时为 nil。
    ///
    /// 输入只有一部分是日期（如 “fix tomorrow”）时不算，以免把普通的说明当成日期。
    static func sinceSuggestion(for query: String) -> ContributorSuggestion? {
        guard let date = sinceDate(for: query) else {
            return nil
        }

        let title = AppLocalization.text(
            "history.search.since",
            date.formatted(date: .abbreviated, time: .omitted)
        )

        return ContributorSuggestion(
            text: query,
            name: title,
            email: nil,
            showsAvatar: false,
            sinceDate: date
        )
    }
}

// MARK: - HistoryGrouping + Presentation

extension HistoryGrouping {
    /// 视图设置菜单里的标题键。
    var titleKey: String {
        switch self {
        case .ungrouped: "history.group.none"
        case .day: "history.group.day"
        case .week: "history.group.week"
        case .month: "history.group.month"
        }
    }

    /// 按模板生成当前语言的日期格式。
    private static func formatter(template: String, calendar: Calendar) -> DateFormatter {
        let formatter = DateFormatter()
        formatter.calendar = calendar
        formatter.timeZone = calendar.timeZone
        formatter.setLocalizedDateFormatFromTemplate(template)
        return formatter
    }

    /// 一组的标题：按天时跟随提交日期格式，按周写出当月第几周与全年第几周，按月写出月份与年份。
    func title(
        of start: Date,
        format: CommitDateFormat,
        now: Date = Date(),
        calendar: Calendar = .current
    ) -> String {
        switch self {
        case .ungrouped:
            return ""

        case .day:
            return format.dayTitle(start, now: now, calendar: calendar)

        case .week:
            let month = Self.formatter(template: "MMMyyyy", calendar: calendar).string(from: start)

            return AppLocalization.text(
                "history.group.weekTitle",
                calendar.component(.weekOfMonth, from: start),
                month,
                calendar.component(.weekOfYear, from: start)
            )

        case .month:
            return Self.formatter(template: "MMMMyyyy", calendar: calendar).string(from: start)
        }
    }
}

// MARK: - HistoryViewSettings + UserDefaults

extension HistoryViewSettings {
    /// 经 `UserDefaults` 读取历史视图设置，供 AppKit 菜单校验与隔离偏好域测试使用。
    init(defaults: UserDefaults = .standard) {
        self.init(persistence: UserDefaultsPersistence(defaults: defaults))
    }
}

// MARK: - HistoryLoadingRow

/// 列表里的加载行：居中的转圈、读取说明与取消按钮；首屏读取画在第一行，续页画在最后一行。
struct HistoryLoadingRow: View {
    /// 读取说明。
    let title: String

    /// 取消这次读取。
    let cancel: () -> Void

    /// 13 pt 文字，整行居中。
    var body: some View {
        HStack(spacing: 6) {
            ProgressView()
                .controlSize(.small)

            Text(title)

            Button(AppLocalization.text("action.cancel"), action: cancel)
                .controlSize(.small)
        }
        .font(.system(size: 13))
        .foregroundStyle(.secondary)
        .frame(maxWidth: .infinity, maxHeight: .infinity)
    }
}
