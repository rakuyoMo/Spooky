import AppKit
import SpookyDomain
import SpookyMacAdapters

// MARK: - Search

extension RepositoryWindowController {
    /// 历史与比较搜索框范围菜单的提交条件顺序，菜单项的 tag 是这里的序号。
    static let historyScopes: [HistorySearchCondition.Kind] = [
        .message,
        .author,
        .committer,
        .file,
        .hash,
        .sinceDate,
        .untilDate,
    ]

    /// 工具栏文件搜索范围：范围切换时沿用当前搜索文本。
    static let fileSearchScopes: [HistoryFileSearchKind] = [.fileName, .path]

    /// 当前工具栏搜索框是否可用。
    var isSearchEnabled: Bool {
        guard !showsManager, session.activeView.supportsSearch else {
            return false
        }

        switch session.activeView {
        case .branchesReview:
            let review = session.branchesReview

            // 分支名范围不依赖详情比较，始终可用
            return review.searchesBranchNames
                || (review.selectedIDs.count == 1 && review.comparison.isActive)

        case .pullRequests:
            return session.pullRequests.detail != nil
                && !session.pullRequests.needsFetch
                && session.pullRequests.comparison.isActive

        default:
            return true
        }
    }

    /// 工具栏里的搜索框；工具栏还没建立时为 nil。
    var searchField: NSSearchField? {
        let item = window?.toolbar?.items.first { $0.itemIdentifier.rawValue == "search" }
        return (item as? NSSearchToolbarItem)?.searchField
    }

    /// 工具栏搜索框：输入即时写入会话，由当前主视图过滤自己的列表。
    func makeSearchItem(_ identifier: NSToolbarItem.Identifier) -> NSToolbarItem {
        let item = NSSearchToolbarItem(itemIdentifier: identifier)
        item.label = AppLocalization.text("action.search")
        item.visibilityPriority = .high
        item.searchField.target = self
        item.searchField.action = #selector(searchChanged(_:))
        configureSearchItem(item)
        return item
    }

    /// 按当前视图设置搜索框：文字、范围菜单、占位文字与补全；仓库管理与不支持过滤的视图中禁用。
    func configureSearchItem(_ item: NSSearchToolbarItem) {
        item.searchField.stringValue = session.searchText
        item.searchField.isEnabled = isSearchEnabled

        // 先清掉上一个视图的范围菜单、占位文字与补全
        item.searchField.searchMenuTemplate = nil
        item.searchField.placeholderString = nil
        item.searchField.delegate = nil
        contributorCompletion.close()

        guard !showsManager else {
            return
        }

        switch session.activeView {
        case .history:
            configureHistorySearch(item.searchField)

        case .workingCopy:
            configureWorkingCopySearch(item.searchField)

        case .fileHistory:
            configureFileHistorySearch(item.searchField)

        case .branchesReview, .pullRequests:
            configureComparisonSearch(item.searchField)

        case .stashes:
            item.searchField.placeholderString = AppLocalization.text("stash.search")

        case .reflog:
            item.searchField.placeholderString = AppLocalization.text("reflog.search")

        default:
            break
        }
    }

    /// ⌘F 与 ⌥⌘F 把焦点交给工具栏搜索框，空间不足而收起时先展开。
    @objc
    func focusSearch() {
        let item = window?.toolbar?.items.first { $0.itemIdentifier.rawValue == "search" }
        (item as? NSSearchToolbarItem)?.beginSearchInteraction()
    }

    /// 过滤面板或整页详情开关变化时，同步工具栏搜索框的文字、菜单、占位与补全。
    func observeHistorySearch() {
        withObservationTracking {
            _ = session.history.primarySearchText
            _ = session.history.primarySearchKind
            _ = session.history.fileSearchText
            _ = session.history.fileSearchKind
            _ = session.history.showsCommitPage
        } onChange: { [weak self] in
            // 变更通知早于新值写入，下一轮主线程再同步并重新订阅。
            Task { @MainActor in
                self?.syncHistorySearchField()
                self?.observeHistorySearch()
            }
        }
    }

    /// 构建 “提交 / 历史 + 变更集” 搜索范围菜单；`commitHeader` 为 nil 时只保留变更集一组。
    ///
    /// - Parameters:
    ///   - commitHeader: 提交组小标题；整页提交详情不需要提交组时传 nil。
    ///   - selectedCommitKind: 当前选中的提交搜索种类。
    ///   - selectedFileKind: 当前选中的变更集文件搜索种类；为 nil 时提交组生效。
    ///   - action: 菜单项点击动作。
    func makeCommitAndFileSearchMenu(
        commitHeader: String?,
        selectedCommitKind: HistorySearchCondition.Kind,
        selectedFileKind: HistoryFileSearchKind?,
        action: Selector
    ) -> NSMenu {
        let menu = NSMenu()

        if let commitHeader {
            menu.addItem(.sectionHeader(title: commitHeader))

            for (index, candidate) in Self.historyScopes.enumerated() {
                let item = NSMenuItem(
                    title: candidate.title,
                    action: action,
                    keyEquivalent: ""
                )
                item.target = self
                item.tag = index
                item.indentationLevel = 1
                item.state = selectedFileKind == nil && candidate == selectedCommitKind ? .on : .off
                menu.addItem(item)
            }
        }

        menu.addItem(.sectionHeader(title: AppLocalization.text("history.changeset")))

        for (index, candidate) in Self.fileSearchScopes.enumerated() {
            let item = NSMenuItem(
                title: candidate.title,
                action: action,
                keyEquivalent: ""
            )
            item.target = self
            item.tag = Self.historyScopes.count + index
            item.indentationLevel = 1
            item.state = candidate == selectedFileKind ? .on : .off
            menu.addItem(item)
        }

        return menu
    }
}

// MARK: - Suggestions

extension RepositoryWindowController {
    /// 工作区搜索的建议：Files 一组，先列按顺序包含输入字符的文件，最后一行按包含输入过滤。
    ///
    /// - Parameters:
    ///   - query: 搜索框的输入。
    ///   - paths: 工作区列表里的路径。
    static func workingCopySuggestions(for query: String, in paths: [String]) -> [ContributorSuggestion] {
        let files = HistorySearchSuggestions.fileMatches(query, in: paths).map { path in
            ContributorSuggestion(text: path, name: path, email: nil, showsAvatar: false, group: .files)
        }

        return files + [ContributorSuggestion.contains(query, group: .files)].compactMap { $0 }
    }

    /// 历史或比较按说明搜索时的建议：说明、作者、提交人与文件四组，各一行按包含输入搜索对应的范围。
    static func messageScopeSuggestions(for query: String) -> [ContributorSuggestion] {
        let groups: [ContributorSuggestion.Group] = [.messages, .authors, .committers, .files]
        return groups.compactMap { ContributorSuggestion.contains(query, group: $0) }
    }

    /// 建议的分组对应的提交搜索范围。
    static func historyScope(of group: ContributorSuggestion.Group) -> HistorySearchCondition.Kind {
        switch group {
        case .messages: .message
        case .authors: .author
        case .committers: .committer
        case .files: .file
        }
    }
}

// MARK: - Private

extension RepositoryWindowController {
    /// 历史的搜索框：按列表态或整页提交详情态写入文字、范围菜单与补全。
    private func configureHistorySearch(_ field: NSSearchField) {
        reconcileCommitPageFileSearch()

        let history = session.history
        let text = (history.showsCommitPage || history.fileSearchKind != nil)
            ? history.fileSearchText
            : history.primarySearchText

        if field.stringValue != text {
            field.stringValue = text
        }

        configureHistorySearchMenu(field)

        guard !history.showsCommitPage, history.fileSearchKind == nil else {
            field.delegate = nil
            contributorCompletion.close()
            return
        }

        attachHistoryCompletion(to: field)
    }

    /// 挂载历史提交搜索的补全弹窗：输入像日期时最前面是 Since Dates 建议，Message 范围给出四组包含建议。
    private func attachHistoryCompletion(to field: NSSearchField) {
        let history = session.history

        contributorCompletion.attach(
            to: field,
            suggestions: { [weak history] query in
                guard let history, !history.showsCommitPage, history.fileSearchKind == nil else {
                    return []
                }

                let since = HistorySearchSuggestions.sinceSuggestion(for: query).map { [$0] } ?? []

                guard history.primarySearchKind != .message else {
                    return since + Self.messageScopeSuggestions(for: query)
                }

                let others = await history.searchSuggestions(for: history.primarySearchKind, matching: query)

                guard !history.showsCommitPage, history.fileSearchKind == nil else {
                    return []
                }

                return since + others
            },
            apply: { [weak self] suggestion in
                guard
                    let self,
                    !session.history.showsCommitPage,
                    session.history.fileSearchKind == nil
                else {
                    return
                }

                if let date = suggestion.sinceDate {
                    session.searchText = ""
                    session.history.searchSince(date)
                    return
                }

                // 分组的建议换到对应的范围
                if let kind = suggestion.group.map(Self.historyScope(of:)) {
                    session.history.setSearchScope(kind)
                }

                session.searchText = suggestion.text
                session.history.setSearchText(suggestion.text)
            }
        )
    }

    /// 工作区的搜索框：范围菜单只有 File 一项；输入时列出按顺序包含输入字符的文件，最后一行按包含输入过滤。
    ///
    /// 选一个文件后搜索框写它的完整路径，列表按这个路径过滤，文件不被选中。
    private func configureWorkingCopySearch(_ field: NSSearchField) {
        let menu = NSMenu()
        let file = NSMenuItem(title: AppLocalization.text("history.search.file"), action: nil, keyEquivalent: "")

        file.state = .on
        menu.addItem(.sectionHeader(title: AppLocalization.text("workspace.title")))
        menu.addItem(file)

        field.searchMenuTemplate = menu
        field.placeholderString = AppLocalization.text("history.search.forFile")

        contributorCompletion.attach(
            to: field,
            suggestions: { [weak session] query in
                Self.workingCopySuggestions(for: query, in: session?.status?.entries.map(\.path) ?? [])
            },
            apply: { [weak session] in session?.searchText = $0.text }
        )
    }

    /// 历史与整页详情的范围菜单与占位文字：整页详情态只保留变更集一组。
    private func configureHistorySearchMenu(_ field: NSSearchField) {
        let history = session.history

        if history.showsCommitPage {
            let effectiveKind = history.fileSearchKind ?? .fileName
            field.searchMenuTemplate = makeCommitAndFileSearchMenu(
                commitHeader: nil,
                selectedCommitKind: history.primarySearchKind,
                selectedFileKind: effectiveKind,
                action: #selector(selectHistorySearchScope(_:))
            )
            field.placeholderString = effectiveKind.placeholder
            return
        }

        let kind = history.primarySearchKind
        field.searchMenuTemplate = makeCommitAndFileSearchMenu(
            commitHeader: AppLocalization.text("history.title"),
            selectedCommitKind: kind,
            selectedFileKind: history.fileSearchKind,
            action: #selector(selectHistorySearchScope(_:))
        )
        field.placeholderString = history.fileSearchKind?.placeholder ?? kind.placeholder
    }

    /// 离开整页详情回到历史列表且文件搜索为空时，清除残留的文件搜索范围以恢复完整菜单。
    private func reconcileCommitPageFileSearch() {
        let history = session.history

        if wasHistoryCommitPage, !history.showsCommitPage, history.fileSearchText.isEmpty {
            history.fileSearchKind = nil
        }

        wasHistoryCommitPage = history.showsCommitPage
    }

    /// 过滤面板或整页详情状态改动后同步搜索框；只在历史视图里同步，不打断正在显示的补全。
    private func syncHistorySearchField() {
        reconcileCommitPageFileSearch()

        guard !showsManager, session.activeView == .history, let field = searchField else {
            return
        }

        let history = session.history
        let text = (history.showsCommitPage || history.fileSearchKind != nil)
            ? history.fileSearchText
            : history.primarySearchText

        if field.stringValue != text {
            field.stringValue = text
        }

        configureHistorySearchMenu(field)

        if !history.showsCommitPage, history.fileSearchKind == nil {
            if field.delegate !== contributorCompletion {
                attachHistoryCompletion(to: field)
            }
        } else {
            field.delegate = nil
            contributorCompletion.close()
        }
    }

    /// 切换历史的搜索范围；整页提交详情只切换变更集文件搜索范围。
    @objc
    private func selectHistorySearchScope(_ sender: NSMenuItem) {
        guard let field = searchField else {
            return
        }

        let history = session.history

        if history.showsCommitPage {
            let index = sender.tag - Self.historyScopes.count

            guard Self.fileSearchScopes.indices.contains(index) else {
                return
            }

            history.fileSearchKind = Self.fileSearchScopes[index]
            session.searchText = history.fileSearchText
            syncHistorySearchField()
            return
        }

        let text = history.fileSearchKind == nil ? field.stringValue : history.primarySearchText

        if Self.historyScopes.indices.contains(sender.tag) {
            history.fileSearchKind = nil
            history.fileSearchText = ""
            session.searchText = text
            history.setSearchScope(Self.historyScopes[sender.tag])
            history.setSearchText(text)
        } else {
            let index = sender.tag - Self.historyScopes.count

            guard Self.fileSearchScopes.indices.contains(index) else {
                return
            }

            let fileText = history.fileSearchKind == nil ? "" : field.stringValue
            history.fileSearchKind = Self.fileSearchScopes[index]
            history.fileSearchText = fileText
            session.searchText = fileText
        }

        syncHistorySearchField()

        if history.fileSearchKind == nil {
            attachHistoryCompletion(to: field)
        }
    }

    /// 键入与清除都经搜索框的动作同步到会话；各视图按自身模式写入对应状态。
    @objc
    private func searchChanged(_ sender: NSSearchField) {
        session.searchText = sender.stringValue

        switch session.activeView {
        case .history:
            if session.history.showsCommitPage {
                session.history.fileSearchKind = session.history.fileSearchKind ?? .fileName
                session.history.fileSearchText = sender.stringValue
            } else if session.history.fileSearchKind != nil {
                session.history.fileSearchText = sender.stringValue
            } else {
                session.history.setSearchText(sender.stringValue)
            }

        case .branchesReview, .pullRequests:
            comparisonSearchChanged(sender.stringValue)

        default:
            break
        }
    }
}

// MARK: - HistoryFileSearchKind + Presentation

extension HistoryFileSearchKind {
    /// 文件搜索范围的菜单名称与占位文字。
    var title: String {
        switch self {
        case .fileName: AppLocalization.text("history.search.fileName")
        case .path: AppLocalization.text("history.search.path")
        }
    }

    /// 当前范围输入框的占位文字。
    var placeholder: String {
        title
    }
}
