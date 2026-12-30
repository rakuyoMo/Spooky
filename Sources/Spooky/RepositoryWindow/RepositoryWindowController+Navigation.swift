import AppKit
import SpookyMacAdapters

// MARK: - Navigation

extension RepositoryWindowController {
    /// 窗口恢复的状态里保存视图引用的键。
    static let viewReferenceKey = "viewReference"

    /// 隐藏窗口标题的偏好键，所有仓库窗口共用。
    static let hidesTitleKey = "hideWindowTitle"

    /// 窗口当前显示的视图：仓库管理，或仓库的主视图与选择。
    var currentReference: ViewReference {
        guard !showsManager, let repository = session.repository else {
            return .repositories
        }

        return .repository(repository, currentDestination)
    }

    /// 视图换过之后：记进后退 / 前进记录，刷新工具栏，按偏好隐藏标题，并让窗口恢复重新保存所在的视图。
    func didChangeView() {
        updateToolbarItems()
        applyTitleVisibility()

        // 按引用显示视图的中途会经过别的视图，由显示完成后统一记录
        guard !isApplyingReference else {
            return
        }

        recordNavigation()
    }

    /// View › Back 与工具栏的后退：回到上一个视图。
    @objc
    func navigateBack() {
        guard let target = navigation.previous else {
            NSSound.beep()
            return
        }

        confirmNavigation(to: target) { [weak self] in
            // 核对期间去了别的视图时，这次后退不再生效
            guard
                let self,
                navigation.previous == target,
                let reference = navigation.goBack()
            else {
                return
            }

            show(reference)
        }
    }

    /// View › Forward 与工具栏的前进：回到下一个视图。
    @objc
    func navigateForward() {
        guard let target = navigation.next else {
            NSSound.beep()
            return
        }

        confirmNavigation(to: target) { [weak self] in
            // 核对期间去了别的视图时，这次前进不再生效
            guard
                let self,
                navigation.next == target,
                let reference = navigation.goForward()
            else {
                return
            }

            show(reference)
        }
    }

    /// 在本窗口显示一个视图引用：仓库管理直接显示；正在显示的仓库只切换视图；
    /// 其它仓库经正常的打开流程在本窗口打开，服务器仓库同样先连接并体检，失败时显示错误。
    func show(_ reference: ViewReference) {
        switch reference {
        case .repositories:
            showRepositories()

        case .repository(let location, let destination):
            guard session.repository != location else {
                display(location, showing: destination)
                return
            }

            coordinator?.openRepository(
                at: location,
                from: self,
                inNewWindow: false,
                showing: destination,
                staysInSource: true
            )
        }
    }

    /// 显示已验证的仓库并切到指定视图；中途经过的视图不记进后退 / 前进记录，只记最终到达的视图。
    func display(_ repository: RepositoryLocation, showing destination: RepositoryDestination) {
        isApplyingReference = true
        display(repository)
        let shown = apply(destination)
        isApplyingReference = false

        // 留在当前视图时不记录：后退 / 前进的位置停在这一步，再按一次接着往前或往后走
        guard shown else {
            window?.toolbar?.validateVisibleItems()
            return
        }

        recordNavigation()
    }

    /// 窗口恢复保存当前视图引用；重新启动后由 `RepositoryWindowRestoration` 读回并重新打开。
    func window(_: NSWindow, willEncodeRestorableState state: NSCoder) {
        state.encode(currentReference.string, forKey: Self.viewReferenceKey)
    }

    /// 按偏好显示或隐藏窗口标题；隐藏时一并去掉标题旁的仓库目录图标。
    func applyTitleVisibility() {
        let hidden = UserDefaults.standard.bool(forKey: Self.hidesTitleKey)
        window?.titleVisibility = hidden ? .hidden : .visible
        window?.representedURL = hidden || showsManager ? nil : session.repository?.localURL
    }

    /// View › Hide Window Title：切换偏好，所有仓库窗口一起生效。
    @objc
    func toggleWindowTitle() {
        let hidden = UserDefaults.standard.bool(forKey: Self.hidesTitleKey)
        UserDefaults.standard.set(!hidden, forKey: Self.hidesTitleKey)

        // 发起的窗口先生效，再同步其它仓库窗口
        applyTitleVisibility()

        for controller in coordinator?.windows ?? [] where controller !== self {
            controller.applyTitleVisibility()
        }
    }

    /// File › New Tab 与标签栏的 “+”：在本窗口所在的标签组末尾加一个显示仓库管理的标签。
    override func newWindowForTab(_: Any?) {
        coordinator?.openTab(after: self)
    }

    /// 后退、前进、标签页与窗口标题的可用性，菜单项同时换上当前状态的标题；动作不属于本组时为 nil。
    func navigationAvailability(of item: any NSValidatedUserInterfaceItem) -> Bool? {
        switch item.action {
        case #selector(navigateBack):
            return navigation.canGoBack

        case #selector(navigateForward):
            return navigation.canGoForward

        case #selector(newWindowForTab(_:)):
            // 系统不支持窗口标签页时隐藏这一项
            (item as? NSMenuItem)?.isHidden = !NSWindow.allowsAutomaticWindowTabbing
            return NSWindow.allowsAutomaticWindowTabbing

        case #selector(toggleWindowTitle):
            let hidden = UserDefaults.standard.bool(forKey: Self.hidesTitleKey)
            (item as? NSMenuItem)?.title = AppLocalization.text(hidden ? "menu.showWindowTitle" : "menu.hideWindowTitle")
            return true

        default:
            return nil
        }
    }
}

// MARK: - Private

extension RepositoryWindowController {
    /// 仓库里当前的主视图与选择；文件、远端、子模块、工作树与嵌套仓库视图缺少所看的对象时按工作区记。
    private var currentDestination: RepositoryDestination {
        let history = session.history

        switch session.activeView {
        case .workingCopy:
            return .workingCopy

        case .history:
            // 整页详情记所看的提交，列表记侧边栏选中的引用
            if history.showsCommitPage, history.selectedIDs.count == 1, let commit = history.selectedIDs.first {
                return .commit(commit)
            }

            return .history(references: history.selectedReferences.sorted())

        case .stashes:
            return .stashes

        case .reflog:
            return .reflog

        case .pullRequests:
            return .pullRequests

        case .branchesReview:
            return .branchesReview

        case .settings:
            return .settings

        case .remote:
            return session.selectedRemote.map { .remote($0) } ?? .workingCopy

        case .submodule:
            return session.submodules.selectedPath.map { .submodule(path: $0) } ?? .workingCopy

        case .worktree:
            return session.worktrees.selectedPath.map { .worktree(path: $0) } ?? .workingCopy

        case .nestedRepository:
            return session.nestedRepositories.selectedPath.map { .nestedRepository(path: $0) } ?? .workingCopy

        case .fileHistory:
            return session.fileHistory.path.map { .fileHistory(path: $0) } ?? .workingCopy

        case .fileContent:
            let content = session.fileContent
            return content.path.map { .file(path: $0, revision: content.revision, mode: content.mode) } ?? .workingCopy
        }
    }

    /// 记下当前视图，刷新后退与前进按钮，并让窗口恢复重新保存所在的视图。
    private func recordNavigation() {
        navigation.record(currentReference)
        window?.toolbar?.validateVisibleItems()
        window?.invalidateRestorableState()
    }

    /// 在已显示的仓库里切到指定视图；筛选的引用都已被删除时留在当前视图，返回 false。
    ///
    /// 文件、远端、子模块、工作树或嵌套仓库已不存在时，由各视图按自己的规则显示空状态或回到工作区。
    private func apply(_ destination: RepositoryDestination) -> Bool {
        switch destination {
        case .workingCopy:
            showWorkingCopy()

        case .history(let references):
            // 引用快照里一个也找不到时不换成空的历史，多选时仍在的照常筛选
            guard references.isEmpty || !session.history.existingReferences(Set(references)).isEmpty else {
                return false
            }

            showHistory()
            session.history.reveal(Set(references))

        case .commit(let commit):
            // 先核对它在历史里的位置，排得很靠后时询问；取消时视图与历史都不变
            session.history.confirmLookup(commit) { [weak self] in
                self?.showCommitPage(commit)
            }

        case .stashes:
            showStashes()

        case .reflog:
            showReflog()

        case .pullRequests:
            showPullRequests()

        case .branchesReview:
            showBranchesReview()

        case .settings:
            showRepositorySettings()

        case .remote(let name):
            session.showRemote(name)

        case .submodule(let path):
            session.showSubmodule(path)

        case .worktree(let path):
            session.showWorktree(path)

        case .nestedRepository(let path):
            session.showNestedRepository(path)

        case .fileHistory(let path):
            session.showFileHistory(path)

        case .file(let path, let revision, let mode):
            session.showFile(path, at: revision, mode: mode)
        }

        return true
    }

    /// 回到全部历史并选中这个提交，再换成整页详情；提交不在已加载的分页里时继续加载去找。
    ///
    /// 中途经过的列表不记进后退 / 前进记录，只记最终到达的整页详情。
    private func showCommitPage(_ commit: String) {
        let applying = isApplyingReference
        isApplyingReference = true

        showHistory()
        session.history.showsCommitPage = true
        session.history.locate(commit)
        session.onActiveViewChange?()

        isApplyingReference = applying

        // 显示视图引用的流程会在结束时统一记录；核对后才切换的，那个流程早已结束，由这里记录
        guard !applying else {
            return
        }

        recordNavigation()
    }

    /// 后退 / 前进的目标是正在显示的仓库里的提交时，先核对它在历史里的位置，排得很靠后时询问；其余目标直接放行。
    ///
    /// - Parameters:
    ///   - target: 后退或前进会到达的视图。
    ///   - proceed: 放行后移动位置并显示目标的步骤。
    private func confirmNavigation(to target: ViewReference, then proceed: @escaping () -> Void) {
        guard
            case .repository(let location, .commit(let commit)) = target,
            location == session.repository
        else {
            proceed()
            return
        }

        session.history.confirmLookup(commit, then: proceed)
    }
}
