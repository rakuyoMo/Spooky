import SpookyMacAdapters
import SwiftUI

// MARK: - FileHistoryTimelineView

/// 文件历史的左栏：文件按钮与提交数，以及按月分组的提交时间线；分组不随历史的分组偏好变化。
struct FileHistoryTimelineView: View {
    /// 同一个月的提交组成一个分组。
    struct MonthSection: Identifiable {
        /// 这个月第一天的开始时刻。
        let month: Date

        /// 这个月的提交，保持 Git 输出的顺序。
        var commits: [HistoryCommit]

        /// 月份即身份。
        var id: Date { month }
    }

    /// 当前仓库会话。
    let session: RepositorySession

    /// 时间线、筛选与选择。
    @Bindable
    var state: FileHistoryState

    /// 文件选择器是否打开。
    @State
    private var choosingFile = false

    /// 按提交人日期把相邻的提交分到同一个月。
    private var sections: [MonthSection] {
        Self.sections(of: state.commits, calendar: .current)
    }

    /// 提交数的文案，读取完成前为空。
    private var countText: String {
        switch state.totalCount {
        case nil: ""
        case 1: AppLocalization.text("fileHistory.oneCommit")
        case let count?: AppLocalization.text("fileHistory.commits", count)
        }
    }

    /// 连接横幅、40 pt 头部、时间线与读取状态。
    var body: some View {
        VStack(spacing: 0) {
            ConnectionStatusView(session: session)

            header
            Divider()

            timeline
                .frame(maxHeight: .infinity)

            if let failure = state.failure {
                FailureDetailsView(failure: failure) { state.reload() }
                    .padding(12)
            }

            // HEAD 移动引起的重读在后台进行，不显示进度
            if state.isLoading, !state.isRefreshingCommits {
                HStack {
                    ProgressView().controlSize(.small)
                    Text(AppLocalization.text("history.loading"))
                }
                .font(.system(size: 11))
                .padding(8)
            }
        }
        .frame(minWidth: 100)
        .onChange(of: session.searchText) { state.search(session.searchText) }
    }

    /// 左侧文件按钮打开文件选择器，右侧是提交数。
    private var header: some View {
        HStack(spacing: 8) {
            Button {
                choosingFile = true
            } label: {
                Text(RepositorySession.fileName(state.path ?? ""))
                    .lineLimit(1)
                    .truncationMode(.middle)
            }
            .buttonStyle(.accessoryBar)
            .help(state.path ?? "")
            .accessibilityLabel(AppLocalization.text("showFile.file"))
            .popover(isPresented: $choosingFile, arrowEdge: .bottom) {
                FileSelectorView(session: session, revision: nil) {
                    choosingFile = false
                    session.showFileHistory($0)
                }
            }

            Spacer(minLength: 4)

            Text(countText)
                .foregroundStyle(.secondary)
        }
        .font(.system(size: 13))
        .padding(.horizontal, 12)
        .frame(height: 40)
        .background(.bar)
    }

    /// 子模块与空结果显示说明，否则显示按月分组的时间线。
    @ViewBuilder
    private var timeline: some View {
        if state.isSubmodule {
            FileNoticeView(message: AppLocalization.text("fileHistory.submodule"))
        } else if state.commits.isEmpty, !state.isLoading, state.failure == nil {
            EmptyStateView(title: AppLocalization.text("history.empty"), message: "", symbol: "clock")
        } else {
            List(selection: $state.selectedID) {
                ForEach(sections) { section in
                    rows(of: section)
                }
            }
            .environment(\.defaultMinListRowHeight, 30)
            .contextMenu(forSelectionType: String.self) { ids in
                if let commit = state.commits.first(where: { ids.contains($0.id) }) {
                    menu(for: commit)
                }
            } primaryAction: { ids in
                // 双击与回车回到对应的提交
                if let commit = state.commits.first(where: { ids.contains($0.id) }) {
                    session.showCommit(commit)
                }
            }
            .accessibilityIdentifier("file-history-commits")
        }
    }

    /// 把相邻的提交按提交人日期所在的月份分组。
    ///
    /// - Parameters:
    ///   - commits: Git 输出顺序的提交。
    ///   - calendar: 决定月份边界的日历。
    static func sections(of commits: [HistoryCommit], calendar: Calendar) -> [MonthSection] {
        var sections: [MonthSection] = []

        for commit in commits {
            let month = calendar.dateInterval(of: .month, for: commit.commitDate)?.start ?? commit.commitDate

            if sections.last?.month == month {
                sections[sections.count - 1].commits.append(commit)
            } else {
                sections.append(MonthSection(month: month, commits: [commit]))
            }
        }

        return sections
    }

    /// 分组标题：本地化的月份与年份，全部大写。
    ///
    /// - Parameters:
    ///   - month: 这个月里的任一时刻。
    ///   - locale: 语言区域，测试固定。
    ///   - calendar: 日历，测试固定。
    static func monthTitle(_ month: Date, locale: Locale, calendar: Calendar) -> String {
        let formatter = DateFormatter()
        formatter.locale = locale
        formatter.calendar = calendar
        formatter.timeZone = calendar.timeZone
        formatter.setLocalizedDateFormatFromTemplate("MMMMyyyy")

        return formatter.string(from: month).uppercased(with: locale)
    }

    /// 时间线的右键菜单：查看这个版本、回到提交、用比较工具比较、恢复与导出。
    @ViewBuilder
    private func menu(for commit: HistoryCommit) -> some View {
        let actions = session.fileHistoryMenuActions(commit)

        ForEach(Array(actions.enumerated()), id: \.element.id) { index, action in
            if index == 3 || index == 4 { Divider() }

            Button(action.title, action: action.perform)
                .disabled(!action.enabled)
        }
    }

    /// 一个月的标题行与提交行，行与行之间不留间隔；第一个提交之后的月份标题有时间线穿过。
    @ViewBuilder
    private func rows(of section: MonthSection) -> some View {
        FileHistoryMonthRow(
            title: Self.monthTitle(section.month, locale: .autoupdatingCurrent, calendar: .current),
            lined: section.id != sections.first?.id
        )
        .listRowInsets(EdgeInsets())

        ForEach(section.commits) { commit in
            FileHistoryCommitRow(commit: commit, first: commit.id == state.commits.first?.id)
                .tag(commit.id)
                .listRowInsets(EdgeInsets())
                .onAppear {
                    state.prepareTarget(commit)
                    loadMoreIfLast(commit)
                }
        }
    }

    /// 列表显示到最后一条时续载下一页。
    private func loadMoreIfLast(_ commit: HistoryCommit) {
        if commit.id == state.commits.last?.id, state.hasMore {
            state.loadNextPage()
        }
    }
}

// MARK: - FileHistoryCommitRow

/// 时间线中的一个提交：左侧时间线节点，其后 32 × 32 的作者头像，再右是第一行标题、第二行短哈希、作者与时间。
private struct FileHistoryCommitRow: View {
    /// 这一行的提交。
    let commit: HistoryCommit

    /// 是否是时间线上的第一个提交：时间线从它的圆点起。
    let first: Bool

    /// 提交日期的显示格式。
    @AppStorage(CommitDateFormat.key)
    private var dateFormat = CommitDateFormat.absolute

    /// 39 pt 高的两行布局；头像距行顶 3 pt，与时间线、文字各隔 8 pt。
    var body: some View {
        HStack(spacing: 8) {
            TimelineMark(first: first)
                .frame(width: 14)

            InitialsAvatar(name: commit.author, email: commit.authorEmail, size: 32)
                .frame(maxHeight: .infinity, alignment: .top)
                .padding(.top, 3)

            VStack(alignment: .leading, spacing: 1) {
                Text(commit.subject)
                    .font(.system(size: 13))
                    .lineLimit(1)
                    .truncationMode(.tail)

                HStack(spacing: 6) {
                    Text(commit.shortID)
                        .font(.system(size: 11, design: .monospaced))

                    Text(commit.author)
                        .font(.system(size: 11))
                        .lineLimit(1)

                    Spacer(minLength: 4)

                    Text(dateFormat.string(from: commit.commitDate))
                        .lineLimit(1)
                        .font(.system(size: 11))
                }
                .foregroundStyle(.secondary)
            }
        }
        .frame(height: 39)
        .accessibilityElement(children: .combine)
    }
}

// MARK: - FileHistoryMonthRow

/// 时间线的月份标题行，高 30 pt、没有底色；有时间线穿过时标题与头像左缘对齐，否则距行左缘 10 pt。
private struct FileHistoryMonthRow: View {
    /// 月份标题。
    let title: String

    /// 是否有时间线穿过。
    let lined: Bool

    /// 时间线占与提交行的节点相同的 14 pt 宽。
    var body: some View {
        HStack(spacing: 8) {
            if lined {
                TimelineLine()
                    .frame(width: 14)
            }

            Text(title)
                .font(.system(size: 11))
                .foregroundStyle(.secondary)
                .lineLimit(1)

            Spacer(minLength: 0)
        }
        .padding(.leading, lined ? 0 : 10)
        .frame(height: 30)
    }
}

// MARK: - TimelineMark

/// 时间线的竖线与节点：连续的蓝色竖线，中间一个空心圆点；第一个提交的竖线从圆点起向下。
private struct TimelineMark: View {
    /// 是否是时间线上的第一个提交。
    let first: Bool

    /// 竖线在下，节点盖在中间。
    var body: some View {
        ZStack {
            // 第一个提交只画行高的下半段
            GeometryReader { proxy in
                TimelineLine()
                    .frame(height: first ? proxy.size.height / 2 : proxy.size.height)
                    .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .bottom)
            }

            Circle()
                .fill(Color(nsColor: .controlBackgroundColor))
                .overlay(Circle().strokeBorder(.secondary, lineWidth: 1.5))
                .frame(width: 9, height: 9)
        }
        .accessibilityHidden(true)
    }
}

// MARK: - TimelineLine

/// 时间线的一段竖线：2 pt 宽，用提交图的蓝色，提交行与月份标题行各画一段，上下相接成一条线。
private struct TimelineLine: View {
    /// 撑满所在的高度。
    var body: some View {
        Rectangle()
            .fill(AppPalette.color("blue_history_graph_line_color"))
            .frame(width: 2)
            .accessibilityHidden(true)
    }
}

// MARK: - FileHistoryDetailView

/// 文件历史的右栏：所选提交的短哈希、悬停出现的动作条与 Diff / Raw 切换，下面是补丁或原文。
struct FileHistoryDetailView: View {
    /// 当前仓库会话。
    let session: RepositorySession

    /// 所选提交的详情状态。
    @Bindable
    var state: FileHistoryState

    /// 鼠标是否在头部上，决定动作条是否显示。
    @State
    private var hovering = false

    /// 内置主题随系统外观切换。
    @Environment(\.colorScheme)
    private var colorScheme

    /// 没有选中提交时显示空状态。
    var body: some View {
        if let commit = state.selectedCommit {
            VStack(spacing: 0) {
                header(commit)

                content(commit)
                    .frame(maxWidth: .infinity, maxHeight: .infinity)
            }
            .reloadsOnDiffPreferenceChange { state.reloadDiffs() }
        } else {
            EmptyStateView(title: AppLocalization.text("history.noSelection"), message: "", symbol: "doc.text")
        }
    }

    /// 动作条：查看这个版本的 Blame、回到提交与比较第一父提交。
    func actions(_ commit: HistoryCommit) -> [FileViewAction] {
        session.fileHistoryHeaderActions(commit)
    }

    /// 40 pt 头部：可选中的短哈希、动作条与 Diff / Raw 分段控件。
    private func header(_ commit: HistoryCommit) -> some View {
        HStack(spacing: 8) {
            Text(commit.shortID)
                .font(.system(size: 13, design: .monospaced))
                .foregroundStyle(.secondary)
                .textSelection(.enabled)

            Spacer(minLength: 8)

            FileActionBar(actions: actions(commit), hovering: hovering)

            FileHistoryDetailPicker(
                mode: $state.detailMode,
                allowsRaw: session.canReadFileHistory(state.targets[commit.id])
            )
            .fixedSize()
        }
        .padding(.horizontal, 20)
        .frame(height: 40)
        .background(FileHeaderBackground())
        .modifier(FileActionHeader(actions: actions(commit), hovering: $hovering))
    }

    /// 补丁、原文或不能显示的说明；读出之前留空。
    @ViewBuilder
    private func content(_ commit: HistoryCommit) -> some View {
        if let failure = state.detailFailure {
            FailureDetailsView(failure: failure) { state.loadDetail() }
                .padding(20)
        } else if state.detailMode == .diff, state.directory.commit != nil {
            ScrollView {
                FileHistoryDirectoryView(session: session, state: state.directory)
            }
            .background(
                TextTheme.current(dark: colorScheme == .dark, in: session.engine.themes).colors["background"]?
                    .calibratedColor ?? .clear
            )
        } else if state.detailMode == .diff, let diff = state.diff, let source = state.detailSource {
            ScrollView {
                ReadOnlyFileDiffView(result: diff, source: source, presentation: .standalone, themes: session.engine.themes) {
                    state.loadDetail(showLarge: true)
                }
            }
            .background(
                TextTheme.current(dark: colorScheme == .dark, in: session.engine.themes).colors["background"]?
                    .calibratedColor ?? .clear
            )
        } else if state.detailMode == .raw, let content = state.content {
            raw(content, commit: commit)
        } else {
            Color.clear
        }
    }

    /// 这个版本的原文；版本中没有这个文件或不能以文本显示时给出说明。
    @ViewBuilder
    private func raw(_ content: FileRevisionContent, commit: HistoryCommit) -> some View {
        switch content.unavailable {
        case .missing:
            FileNoticeView(message: AppLocalization.text("showFile.untracked"))

        case .binary:
            FileNoticeView(message: AppLocalization.text("showFile.binary"))

        case .submodule:
            FileNoticeView(message: AppLocalization.text("showFile.submodule"))

        case nil:
            FileTextView(
                contentID: content.path + "@" + commit.id,
                path: content.path,
                lines: content.lines,
                source: content.source,
                theme: TextTheme.current(dark: colorScheme == .dark, in: session.engine.themes)
            )
        }
    }
}
