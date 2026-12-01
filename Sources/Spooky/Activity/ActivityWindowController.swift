import AppKit
import SpookyDomain
import SwiftUI

// MARK: - ActivityWindowController

/// Activity 保留所有窗口的操作记录与原始日志；工具栏切换 Remote、Repository、Service 三页，清除与搜索只作用于当前页。
@MainActor
final class ActivityWindowController: NSWindowController, NSToolbarDelegate {
    /// 窗口列出的记录。
    let activities: RepositoryActivities

    /// 当前页与搜索词，工具栏与内容共用。
    let state: ActivityWindowState

    /// 551 × 299 pt 的初始内容分为活动列表与日志两栏，清除、分页与搜索放在工具栏；列表与日志延伸到工具栏下面滚动。
    ///
    /// - Parameter activities: 窗口列出的记录，默认是 App 内唯一的活动列表。
    init(activities: RepositoryActivities) {
        let state = ActivityWindowState()
        self.activities = activities
        self.state = state

        let window = NSWindow(
            contentRect: NSRect(x: 0, y: 0, width: 551, height: 299),
            styleMask: [.titled, .closable, .miniaturizable, .resizable, .fullSizeContentView],
            backing: .buffered,
            defer: false
        )
        window.title = AppLocalization.text("activity.title")
        window.contentViewController = NSHostingController(rootView: ActivityView(activities: activities, state: state))
        window.isReleasedWhenClosed = false
        window.tabbingMode = .disallowed

        super.init(window: window)

        // 工具栏会改变窗口的外框，先装好再定尺寸与位置
        configureToolbar()

        // 装入内容会把窗口缩到 SwiftUI 的理想尺寸，先回到初始尺寸；有保存的位置与尺寸时沿用，否则居中。
        window.setContentSize(NSSize(width: 551, height: 299))

        if !window.setFrameUsingName("Spooky.Activity") {
            window.center()
        }

        window.setFrameAutosaveName("Spooky.Activity")
    }

    /// 活动窗口只由代码创建。
    required init?(coder _: NSCoder) { nil }
}

// MARK: - ActivityWindowState

/// Activity 窗口当前的页与搜索词：工具栏写入，列表据此过滤。
@MainActor
@Observable
final class ActivityWindowState {
    /// 当前页，第一次打开是 Remote。
    var kind = ActivityKind.remote

    /// 工具栏搜索框里的文字。
    var query = ""

    /// 当前页里仓库名或日志含有搜索词的记录，忽略大小写；搜索词为空时列出整页。没有仓库的记录只按日志匹配。
    ///
    /// - Parameter items: 全部记录，最新的在前。
    /// - Returns: 保持原有顺序的当前页记录。
    func visibleItems(in items: [RepositoryActivity]) -> [RepositoryActivity] {
        items.filter { activity in
            guard activity.kind == kind else {
                return false
            }

            guard !query.isEmpty else {
                return true
            }

            let matchesName = activity.repository?.name.localizedCaseInsensitiveContains(query) ?? false

            return matchesName || activity.log.localizedCaseInsensitiveContains(query)
        }
    }
}

// MARK: - ActivityView

/// 当前页的记录列表与所选记录的日志，日志可选择复制。
private struct ActivityView: View {
    /// 跨仓库活动数据。
    let activities: RepositoryActivities

    /// 工具栏选的页与搜索词。
    let state: ActivityWindowState

    /// 当前查看的活动。
    @State
    private var selected: UUID?

    /// 当前页里符合搜索词的记录。
    private var visible: [RepositoryActivity] {
        state.visibleItems(in: activities.items)
    }

    /// 左列表与右日志保持独立滚动；换页、清除或搜索后，所选记录不在列表里时选中第一条。
    var body: some View {
        HSplitView {
            activityList

            logPane
        }
        .onChange(of: visible.map(\.id), initial: true) { _, ids in
            if let selected, ids.contains(selected) {
                return
            }

            selected = ids.first
        }
    }

    /// 左栏活动列表：行之间是命名色 `general_border_color` 的横线，行内的边距由行自己留出。
    private var activityList: some View {
        List(visible, selection: $selected) { activity in
            ActivityRow(activity: activity, isSelected: activity.id == selected)
                .listRowInsets(EdgeInsets())
                .listRowSeparator(.visible)
                .listRowSeparatorTint(AppPalette.color("general_border_color"))
                .tag(activity.id)
        }
        .frame(minWidth: 200, idealWidth: 220)
    }

    /// 右栏显示所选活动的原始日志，未选时显示空状态；换一条记录时重建日志区，回到顶部。
    @ViewBuilder
    private var logPane: some View {
        if let activity = visible.first(where: { $0.id == selected }) {
            ActivityLogView(activity: activity)
                .id(activity.id)
                .frame(minWidth: 300, maxWidth: .infinity, maxHeight: .infinity)
        } else {
            Text(AppLocalization.text("activity.empty"))
                .frame(minWidth: 300, maxWidth: .infinity, maxHeight: .infinity)
        }
    }
}
