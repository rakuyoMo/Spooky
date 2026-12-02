import AppKit
import SpookyMacAdapters
import SwiftUI

// MARK: - ContributorSuggestion

/// 搜索框的一条补全建议：贡献者、提交说明或文件路径，选中后整条写进搜索框；历史搜索另有从某天起的日期建议。
struct ContributorSuggestion: Identifiable, Equatable {
    /// 建议所属的分组，弹窗在每组的第一条之前写出组名。
    enum Group: Equatable {
        /// 作者。
        case authors

        /// 提交说明。
        case messages

        /// 提交人。
        case committers

        /// 文件。
        case files

        /// 组名。
        var title: String {
            switch self {
            case .authors: AppLocalization.text("fileHistory.suggestions.authors")
            case .messages: AppLocalization.text("fileHistory.suggestions.messages")
            case .committers: AppLocalization.text("fileHistory.suggestions.committers")
            case .files: AppLocalization.text("fileHistory.suggestions.files")
            }
        }

        /// 按包含输入搜索这一组时的建议写法，如 “Message contains: <输入>”。
        var containsKey: String {
            switch self {
            case .authors: "search.contains.author"
            case .messages: "search.contains.message"
            case .committers: "search.contains.committer"
            case .files: "search.contains.file"
            }
        }
    }

    /// 写进搜索框的文字：“姓名 <邮箱>”，同名有多个邮箱时另有只写姓名的一条。
    let text: String

    /// 姓名，头像按它取首字母。
    let name: String

    /// 邮箱；只写姓名的一条为 nil。
    let email: String?

    /// 贡献者在行首显示头像，文件路径不显示。
    var showsAvatar = true

    /// 日期建议的那一天，接受后换成从这一天起的日期条件，这条建议的文字是原样的输入；其它建议为 nil。
    var sinceDate: Date? = nil

    /// 所属的分组；不分组的建议为 nil。
    var group: Group? = nil

    /// 分组与文字合起来是身份，同一个人可以同时是作者与提交人。
    var id: String { (group.map { "\($0)" } ?? "") + "\n" + text }

    /// 按 “姓名 <邮箱>” 匹配查询：查询的字符按顺序出现即命中，忽略大小写与变音符号；保持贡献者传入的顺序。
    ///
    /// 同名有多个邮箱时，只写姓名的一条排在这个姓名的第一条之前，选它会匹配全部邮箱。
    ///
    /// - Parameters:
    ///   - query: 搜索框的输入。
    ///   - contributors: 按第一次出现的顺序排列的贡献者。
    ///   - group: 建议所属的分组。
    static func matches(
        _ query: String,
        in contributors: [FileContributor],
        group: Group? = nil
    ) -> [Self] {
        let needle = fold(query.trimmingCharacters(in: .whitespaces))

        guard !needle.isEmpty else {
            return []
        }

        let emailCounts = Dictionary(grouping: contributors, by: \.name).mapValues(\.count)
        var named: Set<String> = []
        var suggestions: [Self] = []

        for contributor in contributors {
            let text = contributor.name + " <" + contributor.email + ">"

            guard isSubsequence(needle, of: fold(text)) else {
                continue
            }

            // 同名的第一条之前插入只写姓名的一条
            if emailCounts[contributor.name, default: 0] > 1, named.insert(contributor.name).inserted {
                suggestions.append(Self(text: contributor.name, name: contributor.name, email: nil, group: group))
            }

            suggestions.append(Self(text: text, name: contributor.name, email: contributor.email, group: group))
        }

        return suggestions
    }

    /// 提交说明的建议：标题包含查询（忽略大小写与变音符号）即命中，按传入的顺序，相同的标题只列一次。
    static func messages(_ query: String, in subjects: [String]) -> [Self] {
        let query = query.trimmingCharacters(in: .whitespaces)

        guard !query.isEmpty else {
            return []
        }

        var seen: Set<String> = []

        return subjects
            .filter { $0.localizedStandardContains(query) && seen.insert($0).inserted }
            .map { Self(text: $0, name: $0, email: nil, showsAvatar: false, group: .messages) }
    }

    /// 按包含输入搜索某一组的建议：行里写 “<组> contains: <输入>”，接受后搜索框写原样的输入；输入为空时没有。
    ///
    /// - Parameters:
    ///   - query: 搜索框的输入。
    ///   - group: 搜索的分组，接受后换到对应的范围。
    static func contains(_ query: String, group: Group) -> Self? {
        guard !query.trimmingCharacters(in: .whitespaces).isEmpty else {
            return nil
        }

        return Self(
            text: query,
            name: AppLocalization.text(group.containsKey, query),
            email: nil,
            showsAvatar: false,
            group: group
        )
    }

    /// 比较用的写法：忽略大小写与变音符号。
    private static func fold(_ text: String) -> String {
        text.folding(options: [.caseInsensitive, .diacriticInsensitive], locale: nil)
    }

    /// needle 的字符是否按顺序出现在 haystack 里。
    static func isSubsequence(_ needle: String, of haystack: String) -> Bool {
        var remaining = needle[...]

        for character in haystack where character == remaining.first {
            remaining = remaining.dropFirst()
        }

        return remaining.isEmpty
    }
}

// MARK: - ContributorCompletion

/// 文件历史搜索框的贡献者补全：按作者或提交人范围筛选时，输入的同时在搜索框下方列出仓库的作者。
///
/// 弹窗是挂在仓库窗口上的无边框子窗口，不抢键盘焦点；按键与提交信息的补全一致：↑ ↓ 选择、↩ 接受、⎋ 关闭。
@MainActor
final class ContributorCompletion: NSObject, NSSearchFieldDelegate {
    /// 弹窗的显示模型。
    @Observable
    final class Model {
        /// 当前建议。
        var items: [ContributorSuggestion] = []

        /// 选中的建议位置。
        var selection = 0

        /// 点击建议时接受。
        var onAccept: (ContributorSuggestion) -> Void = { _ in }
    }

    /// 弹窗的最小宽度，比搜索框窄时取这个宽度。
    private static let minimumWidth = 300.0

    /// 弹窗最大高度，超出时滚动。
    private static let maximumHeight = 600.0

    /// 列表最多保留的建议数。
    private static let limit = 100

    /// 建议与选中位置。
    private let model = Model()

    /// 按需创建的子窗口。
    private var panel: NSPanel? = nil

    /// 当前接管的输入框。
    private weak var field: NSTextField? = nil

    /// 按输入给出建议，由接管输入框的一方提供。
    private var provider: @MainActor (String) async -> [ContributorSuggestion] = { _ in [] }

    /// 接受建议后把它交给会话。
    private var apply: (ContributorSuggestion) -> Void = { _ in }

    /// 读取贡献者并筛选的任务，输入变化时取消。
    private var task: Task<Void, Never>? = nil

    /// 弹窗是否正在显示。
    private var isVisible: Bool { panel?.isVisible ?? false }

    /// 接管一个输入框：输入时筛选建议，按键先交给弹窗。
    ///
    /// - Parameters:
    ///   - field: 工具栏里的搜索框或过滤面板里的输入框，重建后重新接管。
    ///   - suggestions: 按输入给出建议；当前范围没有补全时返回空。
    ///   - apply: 接受建议后写入搜索内容；搜索框已显示建议的文字。
    func attach(
        to field: NSTextField,
        suggestions: @escaping @MainActor (String) async -> [ContributorSuggestion],
        apply: @escaping (ContributorSuggestion) -> Void
    ) {
        close()
        self.field = field
        provider = suggestions
        self.apply = apply
        field.delegate = self
    }

    /// 关闭弹窗并清空建议。
    func close() {
        task?.cancel()
        task = nil

        guard let panel else {
            return
        }

        panel.parent?.removeChildWindow(panel)
        panel.orderOut(nil)
        model.items = []
    }

    /// 搜索框内容变化后重新筛选；修订版本范围与空输入不显示建议。
    func controlTextDidChange(_ notification: Notification) {
        guard let field = notification.object as? NSTextField, field === self.field else {
            return
        }

        update(field)
    }

    /// 弹窗显示时处理搜索框的按键：↑ ↓ 移动、↩ 接受、⎋ 关闭，删除后重新筛选，其它命令先关闭弹窗再照常执行。
    func control(_: NSControl, textView _: NSTextView, doCommandBy selector: Selector) -> Bool {
        guard isVisible, !model.items.isEmpty else {
            return false
        }

        switch selector {
        case #selector(NSResponder.moveUp(_:)):
            model.selection = max(0, model.selection - 1)
            return true

        case #selector(NSResponder.moveDown(_:)):
            model.selection = min(model.items.count - 1, model.selection + 1)
            return true

        case #selector(NSResponder.insertNewline(_:)):
            accept(model.items[model.selection])
            return true

        case #selector(NSResponder.cancelOperation(_:)):
            close()
            return true

        // 删除字符时保留弹窗，内容变化后按新的输入重新筛选
        case #selector(NSResponder.deleteBackward(_:)), #selector(NSResponder.deleteWordBackward(_:)):
            return false

        default:
            close()
            return false
        }
    }

    /// 搜索框失去焦点时关闭弹窗。
    func controlTextDidEndEditing(_: Notification) {
        close()
    }
}

// MARK: - Private

extension ContributorCompletion {
    /// 按输入取建议；空输入不显示，读取期间输入又变了，结果作废。
    private func update(_ field: NSTextField) {
        task?.cancel()

        let query = field.stringValue

        guard !query.trimmingCharacters(in: .whitespaces).isEmpty else {
            close()
            return
        }

        let provider = provider

        task = Task { [weak self, weak field] in
            let items = await provider(query)

            guard let self, let field, !Task.isCancelled, field.stringValue == query else {
                return
            }

            show(items, below: field)
        }
    }

    /// 显示或更新建议；没有建议时关闭。
    private func show(_ items: [ContributorSuggestion], below field: NSTextField) {
        guard !items.isEmpty, let window = field.window else {
            close()
            return
        }

        let items = Array(items.prefix(Self.limit))

        if model.items.map(\.id) != items.map(\.id) {
            model.selection = 0
        }

        model.items = items
        model.onAccept = { [weak self] in self?.accept($0) }

        let panel = panel ?? makePanel()
        self.panel = panel
        panel.setFrame(frame(below: field), display: true)

        if panel.parent == nil {
            window.addChildWindow(panel, ordered: .above)
        }

        panel.orderFront(nil)
    }

    /// 把建议写进搜索框并交给会话筛选。
    private func accept(_ suggestion: ContributorSuggestion) {
        close()
        field?.stringValue = suggestion.text
        apply(suggestion)
    }

    /// 无边框、不激活的子窗口，内容是菜单材质的圆角背景与建议列表。
    private func makePanel() -> NSPanel {
        let panel = NSPanel(
            contentRect: NSRect(x: 0, y: 0, width: Self.minimumWidth, height: 100),
            styleMask: [.borderless, .nonactivatingPanel],
            backing: .buffered,
            defer: true
        )
        panel.isOpaque = false
        panel.backgroundColor = .clear
        panel.hasShadow = true
        panel.becomesKeyOnlyIfNeeded = true

        let background = NSVisualEffectView()
        background.material = .menu
        background.state = .active
        background.wantsLayer = true
        background.layer?.cornerRadius = 10
        background.layer?.masksToBounds = true

        let content = ContributorHostingView(rootView: ContributorCompletionList(model: model))
        content.translatesAutoresizingMaskIntoConstraints = false
        background.addSubview(content)

        NSLayoutConstraint.activate([
            content.leadingAnchor.constraint(equalTo: background.leadingAnchor),
            content.trailingAnchor.constraint(equalTo: background.trailingAnchor),
            content.topAnchor.constraint(equalTo: background.topAnchor),
            content.bottomAnchor.constraint(equalTo: background.bottomAnchor),
        ])

        panel.contentView = background
        return panel
    }

    /// 弹窗与搜索框右缘对齐、放在它的下方，至少与搜索框同宽；下方空间不够时放到上方。
    private func frame(below field: NSTextField) -> NSRect {
        let anchor = field.window?.convertToScreen(field.convert(field.bounds, to: nil)) ?? .zero
        let width = max(anchor.width, Self.minimumWidth)
        let height = min(
            CGFloat(ContributorCompletionList.lineCount(model.items)) * ContributorCompletionList.rowHeight
                + ContributorCompletionList.padding * 2,
            Self.maximumHeight
        )
        let below = NSRect(x: anchor.maxX - width, y: anchor.minY - height - 4, width: width, height: height)
        let visible = field.window?.screen?.visibleFrame ?? .infinite

        guard below.minY < visible.minY else {
            return below
        }

        return NSRect(x: below.minX, y: anchor.maxY + 4, width: width, height: height)
    }
}

// MARK: - ContributorHostingView

/// 弹窗不成为主窗口，第一次点击也要直接选中建议。
private final class ContributorHostingView: NSHostingView<ContributorCompletionList> {
    /// 接受不激活窗口的首次点击。
    override func acceptsFirstMouse(for _: NSEvent?) -> Bool { true }
}

// MARK: - ContributorCompletionList

/// 建议列表：每行 18 pt 的首字母头像与 12 pt 的姓名，邮箱用次要色。
private struct ContributorCompletionList: View {
    /// 每行的高度。
    static let rowHeight: CGFloat = 20

    /// 列表四周的内边距。
    static let padding: CGFloat = 6

    /// 弹窗模型。
    let model: ContributorCompletion.Model

    /// 选中行跟随键盘滚动到可见位置。
    var body: some View {
        ScrollViewReader { proxy in
            ScrollView {
                LazyVStack(spacing: 0) {
                    ForEach(Array(model.items.enumerated()), id: \.element.id) { index, item in
                        // 每组的第一条之前写出组名
                        if let group = item.group, index == 0 || model.items[index - 1].group != group {
                            header(group)
                        }

                        row(item, selected: index == model.selection)
                            .id(item.id)
                            .contentShape(Rectangle())
                            .onTapGesture { model.onAccept(item) }
                    }
                }
                .padding(Self.padding)
            }
            .onChange(of: model.selection) {
                guard model.items.indices.contains(model.selection) else { return }

                proxy.scrollTo(model.items[model.selection].id)
            }
        }
    }

    /// 列表占的行数：每条建议一行，每个分组的组名另占一行。
    static func lineCount(_ items: [ContributorSuggestion]) -> Int {
        let headers = items.indices.filter { index in
            items[index].group != nil && (index == 0 || items[index - 1].group != items[index].group)
        }

        return items.count + headers.count
    }

    /// 组名：11 pt 中等字重的二级文字，与建议的姓名左对齐。
    private func header(_ group: ContributorSuggestion.Group) -> some View {
        Text(group.title)
            .font(.system(size: 11, weight: .medium))
            .foregroundStyle(.secondary)
            .padding(.leading, 8)
            .frame(maxWidth: .infinity, minHeight: Self.rowHeight, alignment: .leading)
            .accessibilityAddTraits(.isHeader)
    }

    /// 一行：头像距左 8 pt，与姓名相隔 4 pt；选中行使用强调色底与白字。
    private func row(_ item: ContributorSuggestion, selected: Bool) -> some View {
        HStack(spacing: 4) {
            if item.showsAvatar {
                InitialsAvatar(name: item.name, email: item.email, size: 18)
            }

            Text(label(item, selected: selected))
                .lineLimit(1)
                .truncationMode(.tail)

            Spacer(minLength: 0)
        }
        .font(.system(size: 12))
        .foregroundStyle(selected ? Color.white : Color.primary)
        .padding(.leading, 8)
        .padding(.trailing, 3)
        .frame(height: Self.rowHeight)
        .background(selected ? Color.accentColor : .clear, in: RoundedRectangle(cornerRadius: 5))
        .accessibilityElement(children: .combine)
    }

    /// 姓名之后的邮箱用次要色；选中时与姓名一样是白字。
    private func label(_ item: ContributorSuggestion, selected: Bool) -> AttributedString {
        var label = AttributedString(item.name)

        guard let email = item.email else {
            return label
        }

        var detail = AttributedString(" <" + email + ">")
        detail.foregroundColor = selected ? .white : .secondary
        label += detail

        return label
    }
}
