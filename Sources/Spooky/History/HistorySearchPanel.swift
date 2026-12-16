import AppKit
import SpookyDomain
import SpookyMacAdapters
import SwiftUI

// MARK: - CommitSearchHost

/// 提交过滤面板所需的宿主接口：提供条件列表、条件增删改、结束搜索与补全建议。
@MainActor
protocol CommitSearchHost: AnyObject {
    /// 当前生效的过滤条件。
    var searchConditions: [HistorySearchCondition] { get set }

    /// 当前工具栏默认搜索范围。
    var searchScope: HistorySearchCondition.Kind { get set }

    /// 当前变更集搜索范围。
    var fileSearchKind: HistoryFileSearchKind? { get set }

    /// 当前变更集搜索文本。
    var fileSearchText: String { get set }

    /// 当前比较或提交的变更文件。
    var changes: [CommitFileChange] { get }

    /// 搜索条件改变后的视图专属延迟查询。
    func scheduleSearch()

    /// 清空全部条件并恢复未过滤列表。
    func clearSearch()

    /// 按条件种类与当前输入异步提供补全建议。
    func searchSuggestions(
        for kind: HistorySearchCondition.Kind,
        matching query: String
    ) async -> [ContributorSuggestion]
}

// MARK: - Shared Search Actions

extension CommitSearchHost {
    /// 工具栏搜索框对应的条件：第一个文字条件；没有时为 nil。
    var primarySearchIndex: Int? {
        searchConditions.firstIndex { $0.kind != .date }
    }

    /// 工具栏搜索框显示的文字。
    var primarySearchText: String {
        primarySearchIndex.map { searchConditions[$0].text } ?? ""
    }

    /// 工具栏搜索框的范围：第一个文字条件的种类；没有文字条件时为范围菜单所选的种类。
    var primarySearchKind: HistorySearchCondition.Kind {
        primarySearchIndex.map { searchConditions[$0].kind } ?? searchScope
    }

    /// 当前变更文件按活动搜索范围筛选后的结果。
    var filteredChanges: [CommitFileChange] {
        guard let fileSearchKind, !fileSearchText.isEmpty else {
            return changes
        }

        return changes.filter { file in
            fileSearchKind.matches(path: file.path, originalPath: file.originalPath, query: fileSearchText)
        }
    }

    /// 当前变更文件是否正按非空搜索文本过滤。
    var hasActiveFileSearch: Bool {
        fileSearchKind != nil && !fileSearchText.isEmpty
    }

    /// 清空当前变更集文件搜索。
    func clearFileSearch() {
        fileSearchKind = nil
        fileSearchText = ""
    }

    /// 工具栏搜索框的输入写进第一个文字条件；清空唯一的条件即结束搜索。
    func setSearchText(_ text: String) {
        if let index = primarySearchIndex {
            if text.isEmpty, searchConditions.count == 1 {
                searchConditions = []
            } else {
                searchConditions[index].text = text
            }
        } else if !text.isEmpty {
            searchConditions.insert(HistorySearchCondition(kind: searchScope, text: text), at: 0)
        } else {
            return
        }

        scheduleSearch()
    }

    /// 接受 Since Dates 建议：工具栏搜索框的文字条件换成从这一天起的日期条件，搜索框随之清空。
    func searchSince(_ date: Date) {
        let condition = HistorySearchCondition(kind: .date, relation: .after, date: date)

        if let index = primarySearchIndex {
            searchConditions[index] = condition
        } else {
            searchConditions.append(condition)
        }

        scheduleSearch()
    }

    /// 范围菜单切换种类，第一个文字条件随之改变。
    func setSearchScope(_ kind: HistorySearchCondition.Kind) {
        searchScope = kind

        guard let index = primarySearchIndex, searchConditions[index].kind != kind else {
            return
        }

        searchConditions[index].kind = kind
        scheduleSearch()
    }

    /// 在指定条件后追加一个空的提交信息条件，并返回其身份。
    @discardableResult
    func addSearchCondition(after id: UUID? = nil) -> UUID {
        let index = id.flatMap { id in searchConditions.firstIndex { $0.id == id } }
        let condition = HistorySearchCondition(kind: .message)

        if let index {
            searchConditions.insert(condition, at: index + 1)
        } else {
            searchConditions.append(condition)
        }

        scheduleSearch()
        return condition.id
    }

    /// 移除一个条件并重读结果。
    func removeSearchCondition(_ id: UUID) {
        searchConditions.removeAll { $0.id == id }
        scheduleSearch()
    }

    /// 写回过滤面板修改的条件。
    func updateSearchCondition(_ condition: HistorySearchCondition) {
        guard let index = searchConditions.firstIndex(where: { $0.id == condition.id }) else {
            return
        }

        searchConditions[index] = condition
        scheduleSearch()
    }
}

// MARK: - HistorySearchPanel

/// 列表头下方的搜索过滤面板。
///
/// 只有一个条件时是一条 30 pt 的说明，写出条件与内容，右侧 − 结束搜索、+ 再加一个条件；
/// 两个以上时每个条件一行 38 pt：种类菜单、输入区与 − / +。
struct HistorySearchPanel: View {
    /// 持有搜索条件的宿主状态。
    let host: any CommitSearchHost

    /// 刚加入、需要获得键盘焦点的条件。
    @State
    private var focused: UUID? = nil

    /// 一个条件时是说明条，多个条件时逐行列出；说明条与每个条件行的底部各有一条分隔线。
    var body: some View {
        VStack(spacing: 0) {
            if host.searchConditions.count == 1, let condition = host.searchConditions.first {
                VStack(spacing: 0) {
                    infoBar(condition)
                    Divider()
                }
                .background(.bar)
            } else {
                ForEach(host.searchConditions) { condition in
                    HistorySearchConditionRow(
                        host: host,
                        condition: condition,
                        focused: $focused
                    )
                }
            }
        }
    }

    /// 说明条里条件的内容：文字条件是输入的文字，日期条件是关系与日期。
    static func summary(of condition: HistorySearchCondition) -> String {
        guard condition.kind == .date else {
            return condition.text
        }

        let date = condition.date.formatted(date: .abbreviated, time: .omitted)

        guard condition.relation == .range else {
            return condition.relation.title + " " + date
        }

        let end = condition.endDate.formatted(date: .abbreviated, time: .omitted)
        return condition.relation.title + " " + date + " – " + end
    }

    /// 一个条件时的说明条：“种类: '内容'” 与 − / +。
    private func infoBar(_ condition: HistorySearchCondition) -> some View {
        HStack(spacing: 8) {
            Text(AppLocalization.text("history.search.info", condition.kind.title, Self.summary(of: condition)))
                .font(.system(size: 13))
                .foregroundStyle(.tertiary)
                .lineLimit(1)
                .truncationMode(.tail)

            Spacer(minLength: 0)

            AddRemoveControl { add in
                if add {
                    focused = host.addSearchCondition(after: nil)
                } else {
                    host.clearSearch()
                }
            }
            .frame(width: 48, height: 24)
        }
        .padding(.horizontal, 20)
        .frame(height: 30)
    }
}

// MARK: - HistorySearchConditionRow

/// 过滤面板里的一个条件：种类菜单、文字输入或日期选择，以及 − / +。
private struct HistorySearchConditionRow: View {
    /// 持有搜索条件的宿主状态。
    let host: any CommitSearchHost

    /// 这一行的条件。
    let condition: HistorySearchCondition

    /// 刚加入、需要获得键盘焦点的条件。
    @Binding
    var focused: UUID?

    /// 种类菜单按内容取宽；输入区占满中间，− / + 离右缘 20 pt；上下各留 7 pt，底是头部材质，行底一条分隔线。
    var body: some View {
        HStack(alignment: .top, spacing: 8) {
            Picker("", selection: binding(\.kind)) {
                ForEach(Self.kinds(including: condition.kind), id: \.self) { kind in
                    Text(kind.title).tag(kind)
                }
            }
            .labelsHidden()
            .pickerStyle(.menu)
            .fixedSize()
            .accessibilityLabel(AppLocalization.text("history.search.kind"))

            // 输入区占满中间的宽度，内容放不下时不把两侧的控件挤出去
            Group {
                if condition.kind == .date {
                    dateInput
                } else {
                    textInput
                }
            }
            .frame(maxWidth: .infinity, alignment: .leading)

            AddRemoveControl { add in
                if add {
                    focused = host.addSearchCondition(after: condition.id)
                } else {
                    host.removeSearchCondition(condition.id)
                }
            }
            .frame(width: 48, height: 24)
        }
        .padding(.horizontal, 20)
        .padding(.vertical, 7)
        .background(HeaderMaterial(showsBottomSeparator: true))
    }

    /// 文字条件的输入框，不写占位文字；作者、提交人与文件条件补全。
    private var textInput: some View {
        HistorySearchField(
            text: condition.text,
            focused: focused == condition.id,
            suggestions: { [host, kind = condition.kind] query in
                await host.searchSuggestions(for: kind, matching: query)
            },
            onChange: { text in
                var updated = condition
                updated.text = text
                host.updateSearchCondition(updated)
            },
            onFocus: { focused = nil }
        )
        .frame(height: 24)
    }

    /// 日期条件：关系菜单、日期，区间时另有 “to” 与结束日；列表窄时逐个换行排列。
    private var dateInput: some View {
        ViewThatFits(in: .horizontal) {
            HStack(spacing: 8) {
                relationPicker
                datePicker(\.date)

                if condition.relation == .range {
                    Text(AppLocalization.text("history.search.to"))
                        .fixedSize()

                    datePicker(\.endDate)
                }
            }

            VStack(alignment: .leading, spacing: 6) {
                relationPicker
                datePicker(\.date)

                if condition.relation == .range {
                    HStack(spacing: 8) {
                        Text(AppLocalization.text("history.search.to"))
                            .fixedSize()

                        datePicker(\.endDate)
                    }
                }
            }
        }
    }

    /// 日期关系菜单：之后、之前与区间。
    private var relationPicker: some View {
        HistorySearchRelationPopUp(relation: binding(\.relation))
            .fixedSize()
    }

    /// 种类菜单列出的种类：起止日期只在工具栏的范围菜单里选，行里正用着时才列出。
    private static func kinds(including current: HistorySearchCondition.Kind) -> [HistorySearchCondition.Kind] {
        HistorySearchCondition.Kind.allCases.filter { kind in
            kind == current || ![.sinceDate, .untilDate].contains(kind)
        }
    }

    /// 只选年月日的日期框；大尺寸让右侧的 stepper 带边框。
    private func datePicker(_ keyPath: WritableKeyPath<HistorySearchCondition, Date>) -> some View {
        DatePicker("", selection: binding(keyPath), displayedComponents: .date)
            .labelsHidden()
            .controlSize(.large)
            .fixedSize()
    }

    /// 改动条件的一个属性后交给宿主重读。
    private func binding<Value>(_ keyPath: WritableKeyPath<HistorySearchCondition, Value>) -> Binding<Value> {
        Binding(
            get: { condition[keyPath: keyPath] },
            set: { value in
                var updated = condition
                updated[keyPath: keyPath] = value
                host.updateSearchCondition(updated)
            }
        )
    }
}

// MARK: - HistorySearchField

/// 条件行的文字输入框：输入即写回条件，作者、提交人与文件条件弹出补全。
private struct HistorySearchField: NSViewRepresentable {
    /// 输入框的协调者：接收输入并持有补全。
    @MainActor
    final class Coordinator: NSObject {
        /// 补全弹窗；它同时是输入框的代理。
        let completion = ContributorCompletion()

        /// 写回条件的动作。
        var onChange: (String) -> Void = { _ in }

        /// 按输入给出补全建议，随条件种类更新。
        var suggestions: @MainActor (String) async -> [ContributorSuggestion] = { _ in [] }

        /// 每次输入都写回条件。
        @objc
        func textChanged(_ sender: NSTextField) {
            onChange(sender.stringValue)
        }
    }

    /// 条件当前的文字。
    let text: String

    /// 是否需要获得键盘焦点。
    let focused: Bool

    /// 按输入给出补全建议。
    let suggestions: @MainActor (String) async -> [ContributorSuggestion]

    /// 文字改变后写回条件。
    let onChange: (String) -> Void

    /// 获得焦点后清除焦点请求。
    let onFocus: () -> Void

    /// 建立协调者。
    func makeCoordinator() -> Coordinator { Coordinator() }

    /// 13 pt 的单行输入框，每次输入都发出动作。
    func makeNSView(context: Context) -> NSTextField {
        let field = NSTextField()
        field.font = .systemFont(ofSize: 13)
        field.usesSingleLineMode = true
        field.lineBreakMode = .byClipping
        field.isContinuous = true
        field.target = context.coordinator
        field.action = #selector(Coordinator.textChanged(_:))

        // 补全只接管一次，接管时会关闭弹窗；建议的来源与写回动作经协调者随时更新
        let coordinator = context.coordinator
        coordinator.completion.attach(
            to: field,
            suggestions: { [weak coordinator] query in
                await coordinator?.suggestions(query) ?? []
            },
            apply: { [weak coordinator] in coordinator?.onChange($0.text) }
        )

        return field
    }

    /// 同步文字、补全来源与焦点；接受补全后与键入一样写回条件。
    func updateNSView(_ field: NSTextField, context: Context) {
        context.coordinator.onChange = onChange
        context.coordinator.suggestions = suggestions

        if field.stringValue != text, field.currentEditor() == nil {
            field.stringValue = text
        }

        guard focused else { return }

        Task { @MainActor in
            field.window?.makeFirstResponder(field)
            onFocus()
        }
    }
}

// MARK: - HistorySearchRelationPopUp

/// 日期关系的弹出按钮，标题居中。
private struct HistorySearchRelationPopUp: NSViewRepresentable {
    /// 转发菜单里的选择。
    @MainActor
    final class Coordinator: NSObject {
        /// 选中一种关系后的动作。
        var select: (HistorySearchCondition.DateRelation) -> Void = { _ in }

        /// 菜单项与 `DateRelation.allCases` 依次对应。
        @objc
        func selected(_ sender: NSPopUpButton) {
            let relations = HistorySearchCondition.DateRelation.allCases

            guard relations.indices.contains(sender.indexOfSelectedItem) else {
                return
            }

            select(relations[sender.indexOfSelectedItem])
        }
    }

    /// 条件当前的关系。
    @Binding
    var relation: HistorySearchCondition.DateRelation

    /// 建立协调者。
    func makeCoordinator() -> Coordinator { Coordinator() }

    /// 13 pt 字、标题居中，依次列出之后、之前与区间。
    func makeNSView(context: Context) -> NSPopUpButton {
        let button = NSPopUpButton(frame: .zero, pullsDown: false)
        button.font = .systemFont(ofSize: 13)
        button.alignment = .center
        button.addItems(withTitles: HistorySearchCondition.DateRelation.allCases.map(\.title))
        button.target = context.coordinator
        button.action = #selector(Coordinator.selected(_:))

        return button
    }

    /// 更新选择动作，再选中当前的关系。
    func updateNSView(_ button: NSPopUpButton, context: Context) {
        context.coordinator.select = { relation = $0 }

        let index = HistorySearchCondition.DateRelation.allCases.firstIndex(of: relation) ?? 0
        button.selectItem(at: index)
    }
}

// MARK: - AddRemoveControl

/// − / + 两段的瞬时分段控件：− 在左、+ 在右。
private struct AddRemoveControl: NSViewRepresentable {
    /// 转发分段点击。
    @MainActor
    final class Coordinator: NSObject {
        /// 点击动作，参数为是否点了 +。
        var action: (Bool) -> Void = { _ in }

        /// 第 1 段是 +。
        @objc
        func clicked(_ sender: NSSegmentedControl) {
            action(sender.selectedSegment == 1)
        }
    }

    /// 点击动作，参数为是否点了 +。
    let action: (Bool) -> Void

    /// 建立协调者。
    func makeCoordinator() -> Coordinator { Coordinator() }

    /// 系统的减号与加号模板图，两段宽 20 与 19 pt。
    func makeNSView(context: Context) -> NSSegmentedControl {
        let control = NSSegmentedControl(
            images: [
                NSImage(named: NSImage.removeTemplateName) ?? NSImage(),
                NSImage(named: NSImage.addTemplateName) ?? NSImage(),
            ],
            trackingMode: .momentary,
            target: context.coordinator,
            action: #selector(Coordinator.clicked(_:))
        )
        control.segmentStyle = .texturedRounded
        control.setWidth(20, forSegment: 0)
        control.setWidth(19, forSegment: 1)
        control.setToolTip(AppLocalization.text("history.search.remove"), forSegment: 0)
        control.setToolTip(AppLocalization.text("history.search.add"), forSegment: 1)
        return control
    }

    /// 更新点击动作。
    func updateNSView(_: NSSegmentedControl, context: Context) {
        context.coordinator.action = action
    }
}

// MARK: - Titles

extension HistorySearchCondition.Kind {
    /// 种类菜单与说明条里的名称。
    var title: String {
        switch self {
        case .message: AppLocalization.text("history.search.message")
        case .author: AppLocalization.text("history.search.author")
        case .committer: AppLocalization.text("history.search.committer")
        case .file: AppLocalization.text("history.search.file")
        case .hash: AppLocalization.text("history.search.hash")
        case .date: AppLocalization.text("history.search.date")
        case .sinceDate: AppLocalization.text("history.search.sinceDate")
        case .untilDate: AppLocalization.text("history.search.untilDate")
        }
    }

    /// 输入框的占位文字。
    var placeholder: String {
        switch self {
        case .message: AppLocalization.text("history.search.forMessage")
        case .author: AppLocalization.text("history.search.forAuthor")
        case .committer: AppLocalization.text("history.search.forCommitter")
        case .file: AppLocalization.text("history.search.forFile")
        case .hash: AppLocalization.text("history.search.forHash")
        case .date: ""
        case .sinceDate: AppLocalization.text("history.search.forSinceDate")
        case .untilDate: AppLocalization.text("history.search.forUntilDate")
        }
    }
}

extension HistorySearchCondition.DateRelation {
    /// 关系菜单里的名称。
    var title: String {
        switch self {
        case .after: AppLocalization.text("history.search.after")
        case .before: AppLocalization.text("history.search.before")
        case .range: AppLocalization.text("history.search.range")
        }
    }
}
