import AppKit
import SpookyDomain
import SpookyMacAdapters
import SpookyServices

// MARK: - ComparisonSearchObservationState

/// 上一次同步比较视图工具栏搜索框时看到的上下文，用来区分 Tab 或比较目标实际变化与用户主动切换菜单。
struct ComparisonSearchObservationState: Equatable {
    /// 当前主视图。
    var activeView = RepositoryView.workingCopy

    /// 分支整理的列表选区。
    var branchesSelectedIDs = Set<String>()

    /// 分支整理比较的基准提交。
    var branchesBaseID: String? = nil

    /// 分支整理比较的目标提交。
    var branchesTargetID: String? = nil

    /// 分支整理详情当前是否显示变更集。
    var branchesShowsChangeset = true

    /// 当前选中的 PR/MR 身份。
    var pullRequestID: PullRequestID? = nil

    /// PR/MR 详情当前分段。
    var pullRequestPage = RepositoryPullRequestState.Page.conversation

    /// PR/MR 是否需要先获取源分支提交。
    var pullRequestNeedsFetch = false

    /// PR/MR 比较的基准提交。
    var pullRequestBaseID: String? = nil

    /// PR/MR 比较的目标提交。
    var pullRequestTargetID: String? = nil
}

// MARK: - Comparison Search

extension RepositoryWindowController {
    /// 分支整理或 PR/MR 当前激活的比较状态；其它视图下为 nil。
    var activeComparisonState: RevisionComparisonState? {
        switch session.activeView {
        case .branchesReview: session.branchesReview.comparison
        case .pullRequests: session.pullRequests.comparison
        default: nil
        }
    }

    /// 观察分支整理与 PR/MR 的选中、Tab、加载态与比较搜索字段变化，实时刷新工具栏搜索框。
    func observeComparisonSearch() {
        withObservationTracking {
            _ = session.activeView

            let review = session.branchesReview
            _ = review.selectedIDs
            _ = review.searchesBranchNames
            _ = review.branchSearchText
            _ = review.comparison.base
            _ = review.comparison.target
            _ = review.comparison.showsChangeset
            _ = review.comparison.primarySearchText
            _ = review.comparison.primarySearchKind
            _ = review.comparison.fileSearchText
            _ = review.comparison.fileSearchKind
            _ = review.comparison.searchConditions

            let prs = session.pullRequests
            _ = prs.detail
            _ = prs.needsFetch
            _ = prs.page
            _ = prs.comparison.base
            _ = prs.comparison.target
            _ = prs.comparison.showsChangeset
            _ = prs.comparison.primarySearchText
            _ = prs.comparison.primarySearchKind
            _ = prs.comparison.fileSearchText
            _ = prs.comparison.fileSearchKind
            _ = prs.comparison.searchConditions
        } onChange: { [weak self] in
            // 变更通知早于新值写入，下一轮主线程再同步并重新订阅。
            Task { @MainActor in
                self?.syncComparisonSearch()
                self?.observeComparisonSearch()
            }
        }
    }

    /// 配置分支整理或 PR/MR 工具栏搜索框的菜单、占位文字、文本与补全弹窗。
    func configureComparisonSearch(_ field: NSSearchField) {
        syncComparisonDefaultScopeIfNeeded()

        guard let comparison = activeComparisonState else {
            return
        }

        let menu = makeCommitAndFileSearchMenu(
            commitHeader: AppLocalization.text("compare.commits"),
            selectedCommitKind: comparison.primarySearchKind,
            selectedFileKind: comparison.fileSearchKind,
            action: #selector(selectComparisonSearchScope(_:))
        )

        // 分支整理的菜单最前面多一节 “分支”，分支名范围下只按分支名过滤列表，不挂补全
        if session.activeView == .branchesReview {
            let review = session.branchesReview
            let isBranchScope = review.activeSearchScope == .branchName
            insertBranchSearchSection(into: menu, isSelected: isBranchScope)

            if isBranchScope {
                field.searchMenuTemplate = menu
                field.placeholderString = AppLocalization.text("review.search.branchName")

                let text = review.activeSearchText

                if field.stringValue != text {
                    field.stringValue = text
                }

                field.delegate = nil
                contributorCompletion.close()
                return
            }
        }

        field.searchMenuTemplate = menu
        field.placeholderString = comparison.fileSearchKind?.placeholder ?? comparison.primarySearchKind.placeholder

        guard isSearchEnabled else {
            field.stringValue = ""
            field.delegate = nil
            contributorCompletion.close()
            return
        }

        let text = comparison.fileSearchKind == nil ? comparison.primarySearchText : comparison.fileSearchText

        if field.stringValue != text {
            field.stringValue = text
        }

        if comparison.fileSearchKind == nil {
            if field.delegate !== contributorCompletion {
                attachComparisonCompletion(to: field)
            }
        } else {
            field.delegate = nil
            contributorCompletion.close()
        }
    }

    /// 比较视图搜索框输入改变时写入分支名、提交或变更集条件；提交或变更集的文本非空时自动切到对应的 Tab。
    func comparisonSearchChanged(_ text: String) {
        guard isSearchEnabled else {
            return
        }

        // 分支整理全部搜索范围与自动切页规则由无头状态机统一协调
        if session.activeView == .branchesReview {
            _ = session.branchesReview.updateSearchText(text)
            comparisonSearchObservation = currentComparisonObservation
            return
        }

        guard let comparison = activeComparisonState else {
            return
        }

        if comparison.fileSearchKind != nil {
            comparison.fileSearchText = text

            if !text.isEmpty {
                switchComparisonTab(toChangeset: true)
            }
        } else {
            comparison.setSearchText(text)

            if !text.isEmpty {
                switchComparisonTab(toChangeset: false)
            }
        }
    }
}

// MARK: - Private

extension RepositoryWindowController {
    /// 读取当前的比较上下文快照，用于判断是否发生了实际的视图、Tab 或比较目标变更。
    private var currentComparisonObservation: ComparisonSearchObservationState {
        ComparisonSearchObservationState(
            activeView: session.activeView,
            branchesSelectedIDs: session.branchesReview.selectedIDs,
            branchesBaseID: session.branchesReview.comparison.base?.id,
            branchesTargetID: session.branchesReview.comparison.target?.id,
            branchesShowsChangeset: session.branchesReview.comparison.showsChangeset,
            pullRequestID: session.pullRequests.detail?.id,
            pullRequestPage: session.pullRequests.page,
            pullRequestNeedsFetch: session.pullRequests.needsFetch,
            pullRequestBaseID: session.pullRequests.comparison.base?.id,
            pullRequestTargetID: session.pullRequests.comparison.target?.id
        )
    }

    /// 观察器触发后刷新比较视图的工具栏搜索框启用态、内容与菜单。
    private func syncComparisonSearch() {
        syncComparisonDefaultScopeIfNeeded()

        guard
            !showsManager,
            session.activeView == .branchesReview || session.activeView == .pullRequests,
            let field = searchField
        else {
            return
        }

        field.isEnabled = isSearchEnabled
        configureComparisonSearch(field)
    }

    /// 仅在实际 Tab 变更、进入视图或新打开比较时按空搜索规则同步默认范围，不覆写用户菜单选择。
    private func syncComparisonDefaultScopeIfNeeded() {
        let previous = comparisonSearchObservation
        let current = currentComparisonObservation
        comparisonSearchObservation = current

        guard !showsManager else {
            return
        }

        switch session.activeView {
        case .branchesReview:
            let openedComparison = current.branchesBaseID != nil
                && current.branchesTargetID != nil
                && (
                    previous.branchesBaseID != current.branchesBaseID
                        || previous.branchesTargetID != current.branchesTargetID
                )

            guard
                previous.activeView != .branchesReview
                || previous.branchesSelectedIDs.count != 1
                || previous.branchesShowsChangeset != current.branchesShowsChangeset
                || openedComparison
            else {
                return
            }

            session.branchesReview.syncDefaultScopeForTab(showsChangeset: current.branchesShowsChangeset)

        case .pullRequests:
            guard session.pullRequests.detail != nil, !current.pullRequestNeedsFetch else {
                return
            }

            let openedComparison = current.pullRequestBaseID != nil
                && current.pullRequestTargetID != nil
                && (
                    previous.pullRequestBaseID != current.pullRequestBaseID
                        || previous.pullRequestTargetID != current.pullRequestTargetID
                )

            guard
                previous.activeView != .pullRequests
                || previous.pullRequestPage != current.pullRequestPage
                || previous.pullRequestID != current.pullRequestID
                || previous.pullRequestNeedsFetch != current.pullRequestNeedsFetch
                || openedComparison
            else {
                return
            }

            applyDefaultComparisonScope(
                to: session.pullRequests.comparison,
                isChangesetTab: current.pullRequestPage == .changeset,
                isCommitsTab: current.pullRequestPage == .commits
            )

        default:
            break
        }
    }

    /// 按目标 Tab 在空搜索状态下设置默认范围：变更集默认文件名，提交默认回到提交范围。
    private func applyDefaultComparisonScope(
        to comparison: RevisionComparisonState,
        isChangesetTab: Bool,
        isCommitsTab: Bool
    ) {
        if isChangesetTab, comparison.searchConditions.isEmpty, comparison.fileSearchText.isEmpty {
            comparison.fileSearchKind = .fileName
        } else if isCommitsTab, comparison.fileSearchText.isEmpty {
            comparison.fileSearchKind = nil
        }
    }

    /// 在分支整理与 PR/MR 中切换当前比较的显示 Tab。
    private func switchComparisonTab(toChangeset: Bool) {
        switch session.activeView {
        case .branchesReview:
            session.branchesReview.comparison.showsChangeset = toChangeset

        case .pullRequests:
            session.pullRequests.page = toChangeset ? .changeset : .commits
            session.pullRequests.comparison.showsChangeset = toChangeset

        default:
            break
        }

        comparisonSearchObservation = currentComparisonObservation
    }

    /// 挂载比较提交搜索的补全弹窗：含 Since Date、Message 下 4 组建议与范围贡献者 / 文件补全。
    private func attachComparisonCompletion(to field: NSSearchField) {
        contributorCompletion.attach(
            to: field,
            suggestions: { [weak self] query in
                guard
                    let self,
                    isSearchEnabled,
                    let comparison = activeComparisonState,
                    comparison.fileSearchKind == nil
                else {
                    return []
                }

                let since = HistorySearchSuggestions.sinceSuggestion(for: query).map { [$0] } ?? []

                guard comparison.primarySearchKind != .message else {
                    return since + Self.messageScopeSuggestions(for: query)
                }

                let others = await comparison.searchSuggestions(for: comparison.primarySearchKind, matching: query)

                guard comparison.fileSearchKind == nil else {
                    return []
                }

                return since + others
            },
            apply: { [weak self] suggestion in
                self?.applyComparisonSuggestion(suggestion)
            }
        )
    }

    /// 接受比较提交搜索的补全或日期建议，同步写回条件并切到提交 Tab。
    private func applyComparisonSuggestion(_ suggestion: ContributorSuggestion) {
        guard isSearchEnabled, let comparison = activeComparisonState, comparison.fileSearchKind == nil else {
            return
        }

        if let date = suggestion.sinceDate {
            session.searchText = ""
            comparison.searchSince(date)
            switchComparisonTab(toChangeset: false)
            return
        }

        if let kind = suggestion.group.map(Self.historyScope(of:)) {
            comparison.setSearchScope(kind)
        }

        session.searchText = suggestion.text
        comparison.setSearchText(suggestion.text)
        switchComparisonTab(toChangeset: false)
    }

    /// 在放大镜菜单中主动切换比较搜索范围：保留用户当前选中的范围而不自动改切 Tab。
    @objc
    private func selectComparisonSearchScope(_ sender: NSMenuItem) {
        guard let field = searchField, let comparison = activeComparisonState else {
            return
        }

        if session.activeView == .branchesReview {
            selectBranchesReviewComparisonScope(sender, in: field)
            return
        }

        let text = comparison.fileSearchKind == nil ? field.stringValue : comparison.primarySearchText

        if Self.historyScopes.indices.contains(sender.tag) {
            comparison.fileSearchKind = nil
            comparison.fileSearchText = ""
            session.searchText = text
            comparison.setSearchScope(Self.historyScopes[sender.tag])
            comparison.setSearchText(text)
        } else {
            let index = sender.tag - Self.historyScopes.count

            guard Self.fileSearchScopes.indices.contains(index) else {
                return
            }

            let fileText = comparison.fileSearchKind == nil ? "" : field.stringValue
            comparison.fileSearchKind = Self.fileSearchScopes[index]
            comparison.fileSearchText = fileText
            session.searchText = fileText
        }

        configureComparisonSearch(field)

        if comparison.fileSearchKind == nil, isSearchEnabled {
            attachComparisonCompletion(to: field)
        }
    }

    /// 将分支整理搜索菜单项委托给无头状态机切换提交或变更集范围，并同步刷新搜索框与补全弹窗。
    private func selectBranchesReviewComparisonScope(_ sender: NSMenuItem, in field: NSSearchField) {
        let scope: HeadlessBranchesReviewSearchScope

        if Self.historyScopes.indices.contains(sender.tag) {
            scope = .commit(Self.historyScopes[sender.tag])
        } else {
            let index = sender.tag - Self.historyScopes.count

            guard Self.fileSearchScopes.indices.contains(index) else {
                return
            }

            scope = .changeset(Self.fileSearchScopes[index].headless)
        }

        let outcome = session.branchesReview.selectSearchScope(scope)

        guard outcome.accepted else {
            return
        }

        session.searchText = outcome.activeText
        configureComparisonSearch(field)

        if session.branchesReview.comparison.fileSearchKind == nil, isSearchEnabled {
            attachComparisonCompletion(to: field)
        }
    }

    /// 在放大镜菜单中选 “分支名”：回到分支名范围，搜索框显示保留着的分支名搜索文本。
    @objc
    private func selectBranchNameSearchScope(_: NSMenuItem) {
        guard let field = searchField, session.activeView == .branchesReview else {
            return
        }

        let outcome = session.branchesReview.selectSearchScope(.branchName)
        session.searchText = outcome.activeText
        configureComparisonSearch(field)
    }

    /// 在分支整理的搜索菜单最前面插入 “分支” 一节；选中时取消提交与变更集各项的勾选。
    ///
    /// - Parameters:
    ///   - menu: 已构建好的 “提交 + 变更集” 菜单。
    ///   - isSelected: 当前范围是否为分支名。
    private func insertBranchSearchSection(into menu: NSMenu, isSelected: Bool) {
        if isSelected {
            for item in menu.items {
                item.state = .off
            }
        }

        let item = NSMenuItem(
            title: AppLocalization.text("review.search.branchName"),
            action: #selector(selectBranchNameSearchScope(_:)),
            keyEquivalent: ""
        )
        item.target = self
        item.indentationLevel = 1
        item.state = isSelected ? .on : .off

        menu.insertItem(.sectionHeader(title: AppLocalization.text("branch.group")), at: 0)
        menu.insertItem(item, at: 1)
    }
}
