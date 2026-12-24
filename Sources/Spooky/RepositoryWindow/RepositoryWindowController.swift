import AppKit
import SpookyMacAdapters
import SwiftUI

// MARK: - RepositoryWindowController

/// 仓库窗口的 AppKit 外壳，负责两层分栏、极窄版式、工具栏与错误 sheet。
@MainActor
final class RepositoryWindowController: NSWindowController, NSWindowDelegate,
    NSToolbarDelegate, NSUserInterfaceValidations
{
    /// 首次打开或恢复失败时使用的内容尺寸。
    static let defaultContentSize = NSSize(width: 1000, height: 540)

    /// 窗口位置与尺寸的 autosave 名称。
    private static let frameName = "Spooky.RepositoryWindow"

    /// 还没有记下宽度时，仓库视图外层侧边栏的宽度，不随窗口宽度变化。
    static let repositorySidebarWidth: CGFloat = 428

    /// 历史的提交列表与提交详情所在内层分栏在常规版式下的 autosave 名称。
    private static let historySplitName = "Spooky.History"

    /// 每个窗口独立拥有读取任务与选区。
    let session: RepositorySession

    /// 工具栏上可以放的自定义按钮，所有仓库窗口共用。
    let toolbarButtons: CustomToolbarButtonStore

    /// 侧边栏呈现方式的偏好；测试使用独立偏好域。
    let sidebarDefaults: UserDefaults

    /// 窗口是否正在显示仓库管理。
    private(set) var showsManager = true

    /// 当前打开请求，关闭窗口或改选目录时取消。
    var openingRequest: UUID?

    /// 本窗口的后退 / 前进记录。
    var navigation = NavigationHistory()

    /// 工具栏 Clone 项弹出的最近克隆。
    var clonePopover: NSPopover?

    /// 上次打开 Repository › LFS 时读到启用了 Git LFS 的仓库；没有启用或换了仓库时，LFS 各项不可用。
    var lfsEnabledRepository: RepositoryLocation?

    /// 正在按视图引用切换视图，中途经过的视图不记进后退 / 前进记录。
    var isApplyingReference = false

    /// 跨窗口的打开与记录管理。
    private(set) weak var coordinator: SpookyApplicationController?

    /// 仓库管理或仓库视图当前排成的版式，随 View › Window Layout 的选择与内容区的宽度切换。
    var layout = RepositoryWindowLayout.regular

    /// 侧边栏与详情的外层分栏，仓库管理在极窄版式里是上下排列的书签列表与详情；极窄版式的仓库视图没有。
    ///
    /// 所有仓库窗口共用分栏的尺寸记录，所以被换下的分栏立刻清掉 autosave 名称，脱离窗口后不再写它。
    var outerSplit: NSSplitViewController? {
        didSet {
            // 重新赋成同一个分栏时它仍在窗口里，保留名称
            guard let oldValue, oldValue !== outerSplit else {
                return
            }

            oldValue.splitView.autosaveName = nil
        }
    }

    /// 使用悬浮侧边栏时的窗口内容；固定分栏与仓库管理时为 nil。
    var overlayContent: RepositoryOverlayViewController?

    /// 两种呈现方式共用同一个侧边栏，保留展开状态与滚动位置。
    var sidebarController: NSViewController?

    /// 本窗口最近一次常规版式的可见性；首次打开固定侧边栏时由既有分栏恢复规则决定。
    var regularSidebarShown: Bool?

    /// 极窄版式视图导航的状态。
    let compactNavigation = CompactNavigationState()

    /// 常规版式里各分栏首栏定下的宽度，键是分栏的 autosave 名称：分栏装入窗口或分隔线被移动时记下，窗口变窄压窄分栏时不变。
    var settledSplitWidths: [String: CGFloat] = [:]

    /// 进入极窄版式时各分栏首栏定下的宽度；回到常规版式后放回。
    var regularSplitWidths: [String: CGFloat] = [:]

    /// 正在把分栏装入窗口或放回记下的宽度，期间分隔线的移动不算定下新的宽度。
    var isArrangingSplits = false

    /// 工作区的列表与详情分栏。
    var workingCopySplit: NSSplitViewController?

    /// 冲突向导出现前可见分栏的宽度；悬浮或隐藏侧边栏时不记录它的宽度。
    var widthsBeforeConflictWizard: (sidebar: CGFloat?, list: CGFloat?)? = nil

    /// 历史、整页提交详情与文件历史拥有各自保存宽度的内层分栏。
    var historySplit: NSSplitViewController?

    /// 窗口级快捷键跨越 AppKit 文件列表与 SwiftUI 信息框。
    private var keyMonitor: Any?

    /// 观察工具栏的显示方式，改变后重写提示。
    var displayModeObservation: NSKeyValueObservation?

    /// 应用级侧边栏偏好的主线程观察，随窗口控制器释放。
    var sidebarPresentationObservation: (any NSObjectProtocol)?

    /// 文件历史与比较搜索框的贡献者补全。
    let contributorCompletion = ContributorCompletion()

    /// 上一次同步历史搜索时是否处于整页提交详情态，用于回到历史列表时清理空文件搜索范围。
    var wasHistoryCommitPage = false

    /// 上一次同步比较视图工具栏搜索框时看到的上下文，用来区分实际 Tab 变化与菜单主动切换。
    var comparisonSearchObservation = ComparisonSearchObservationState()

    /// Edit 菜单撤销与重做的本仓库写操作，栈与同一仓库的其它窗口共用。
    lazy var repositoryUndoManager = RepositoryUndoManager(session: session)

    /// 文本框与提交信息编辑框自己的文字撤销。
    let textUndoManager = UndoManager()

    /// 本窗口仓库的自动获取：只在窗口显示仓库、没有挂 sheet 时进行，App 在后台也照常。
    lazy var autoFetch = RepositoryAutoFetch(session: session) { [weak self] in
        self.map { !$0.showsManager && $0.window?.attachedSheet == nil } ?? false
    }

    /// 创建原生窗口；窗口按系统偏好参与标签页，并以视图引用参与系统的窗口恢复。
    ///
    /// - Parameters:
    ///   - coordinator: 跨窗口的打开与记录管理。
    ///   - session: 窗口独立拥有的仓库会话。
    ///   - toolbarIdentifier: 工具栏标识；标识相同的工具栏同步显示方式与排布，App 的仓库窗口都用默认的标识。
    ///   - toolbarButtons: 工具栏上可以放的自定义按钮；测试传入读写独立偏好域的存取。
    ///   - sidebarDefaults: 侧边栏呈现方式的偏好域。
    init(
        coordinator: SpookyApplicationController,
        session: RepositorySession? = nil,
        toolbarIdentifier: NSToolbar.Identifier = RepositoryToolbar.identifier,
        toolbarButtons: CustomToolbarButtonStore? = nil,
        sidebarDefaults: UserDefaults = .standard
    ) {
        self.coordinator = coordinator
        let session = session ?? RepositorySession(engine: coordinator.engine)
        self.session = session
        self.toolbarButtons = toolbarButtons ?? session.engine.toolbarButtons
        self.sidebarDefaults = sidebarDefaults

        let window = RepositoryWindow(
            contentRect: NSRect(x: 0, y: 0, width: 1000, height: 540),
            styleMask: [.titled, .closable, .miniaturizable, .resizable, .fullSizeContentView],
            backing: .buffered,
            defer: false
        )
        window.isReleasedWhenClosed = false
        window.tabbingMode = .automatic
        window.collectionBehavior = [.fullScreenPrimary]

        // 重新启动时由恢复类按保存的视图引用重建窗口
        window.identifier = RepositoryWindowRestoration.identifier
        window.restorationClass = RepositoryWindowRestoration.self
        window.isRestorable = true
        super.init(window: window)

        window.delegate = self
        configureWorkingCopyKeys()
        configureCommentPrompt()
        configureExternalToolPrompts()
        session.onFailure = { [weak self] in self?.showFailure($0) }
        session.onReadFailure = { [weak self] in self?.presentReadFailure($0, $1) }

        session.history.onFailure = { [weak self] error in
            guard let self else { return }

            if error is RemoteConnectionError {
                self.session.reconnect()
            } else {
                let failure = AppFailure(error: error, opening: false, location: self.session.repository)
                presentReadFailure(error, failure)
            }
        }

        // 断线写入的核对结果、写入后的跨窗口刷新与视图回退都由窗口承接。
        session.onRecovery = { [weak self] in self?.showRecovery($0, snapshot: $1) }

        session.onWriteFinished = { [weak self] location in
            guard let self else { return }
            self.coordinator?.repositoryChanged(location, by: self)
        }

        session.onStashRequest = { [weak self] in self?.presentStash($0) }
        session.onRevisionRequest = { [weak self] in self?.presentRevisionDialog($0) }
        session.onRewriteRequest = { [weak self] in self?.presentRewrite($0) }

        session.onViewReset = { [weak self] in
            guard let self, !self.showsManager else { return }
            configureRepositoryView()
        }

        // 文件视图与提交详情的入口在内容区里，切换主视图后同样重建分栏
        session.onActiveViewChange = { [weak self] in
            guard let self, !self.showsManager else { return }
            configureRepositoryView()
        }

        // 文件操作的参数表单与多按钮询问同样以窗口的 sheet 呈现
        session.onFileRequest = { [weak self] in self?.presentFileRequest($0) }

        // 分支、标签与远端管理的对话框与询问同样以窗口的 sheet 呈现
        session.onReferenceRequest = { [weak self] in self?.presentReferenceRequest($0) }

        // 子模块与工作树的对话框与询问同样以窗口的 sheet 呈现
        session.submodules.onRequest = { [weak self] in self?.presentSubmoduleRequest($0) }
        session.worktrees.onRequest = { [weak self] in self?.presentWorktreeRequest($0) }

        // 请求视图的对话框同样以窗口的 sheet 呈现
        session.pullRequests.onRequest = { [weak self] in self?.presentPullRequestRequest($0) }

        // 子模块、父仓库与工作树在本窗口、新标签或新窗口打开
        session.onOpenRepository = { [weak self] location, target in self?.openRepository(at: location, in: target) }
        session.onOpenInTerminal = { [weak self] in self?.openLocationInTerminal($0) }

        // 批量归档对话框与自动归档的确认同样以窗口的 sheet 呈现
        configureBranchesReview()

        // 侧边栏与标签菜单预选了分支或版本的同步对话框同样以窗口的 sheet 呈现
        session.onSyncRequest = { [weak self] in self?.presentSyncDialog($0.kind, preselecting: $0.preselection) }

        // 本地分支拖到远端分支时的 Push Branch 对话框同样以窗口的 sheet 呈现
        session.onPushBranchRequest = { [weak self] in self?.presentPushBranchDialog($0) }

        // 会话里的确认以确认版对话框挂成 sheet
        session.onConfirm = { [weak self] in self?.showConfirmation($0) }

        // 进行中的操作没有任何改动时，空提交的确认以系统提示框挂成 sheet
        session.onEmptyCommitPrompt = { [weak self] in self?.showEmptyCommitPrompt($0) }

        showRepositories()
        configureToolbar(toolbarIdentifier)
        restoreFrame()
        observeToolbarState()
        observeConnectionState()
        observeWorkspaceProgress()
        observeConflictWizard()
        observeHostingAccounts(previous: session.pullRequests.accounts.items)
        observeRemotes(previous: session.history.snapshot?.remoteSettingsDigests)
        observeSubtitle()
        observeHistorySearch()
        observeComparisonSearch()
        autoFetch.start()
        observeSheets()
        observeSplitDividers()
        observeSidebarPresentation()
    }

    /// 窗口由代码构建，不从归档恢复控制器。
    required init?(coder _: NSCoder) {
        nil
    }

    /// 释放偏好的通知观察，关闭的窗口不再接收应用级模式变化。
    isolated deinit {
        if let sidebarPresentationObservation {
            NotificationCenter.default.removeObserver(sidebarPresentationObservation)
        }
    }

    /// 显示已验证的仓库，并立即开始读取工作区。
    func display(_ repository: RepositoryLocation) {
        let sameRepositoryView = session.repository == repository && !showsManager
        session.display(repository)
        showsManager = false
        window?.title = repository.name
        updateSubtitle()
        window?.representedURL = repository.localURL

        // 仓库视图进入窗口或换了仓库时，按 “进入时获取” 开关触发获取或重新计时
        if !sameRepositoryView {
            configureRepositoryView()
            autoFetch.entered()
        }

        showWindow(nil)
        window?.makeKeyAndOrderFront(nil)

        // 从仓库管理回到仓库时恢复前台轮询；重新显示总是读取一次完整状态。
        session.setActive(true)

        if !session.isRefreshing {
            session.refresh(full: true)
        }
    }

    /// 在同一个窗口显示仓库管理，保留当前仓库会话供再次打开。
    @objc
    func showRepositories() {
        guard let coordinator else {
            return
        }

        // 只从仓库视图离开时记下侧边栏的显隐与宽度；丢失页与克隆进度页没有侧边栏，沿用之前记下的
        if !showsManager, layout == .regular, hasRepositoryContent {
            regularSidebarShown = isSidebarShown
            rememberRegularSplitWidths()
        }

        showsManager = true
        window?.title = AppLocalization.text("repositories.title")
        updateSubtitle()
        window?.representedURL = nil
        workingCopySplit = nil
        historySplit = nil

        // 管理页显示期间保留仓库会话，但按后台频率轮询；自动获取暂停，回到仓库时重新计时
        session.setActive(false)
        autoFetch.pause()

        // 侧边栏与详情区共用本窗口的仓库管理状态
        let manager = RepositoryManagerController(
            bookmarks: coordinator.bookmarks,
            session: session,
            coordinator: coordinator
        )
        manager.window = self

        let detail = NSHostingController(rootView: RepositoryManagerDetailView(manager: manager))
        detail.sizingOptions = [.minSize]

        installManager(sidebar: BookmarkSidebarController(manager: manager), detail: detail)
        coordinator.bookmarks.validate(hosts: coordinator.engine.hosts)
        didChangeView()
    }

    /// 打开的仓库找不到或连不上时，整个窗口换成丢失页；会话与上一个仓库的连接一并交还。页面出现后随即重试一次。
    ///
    /// - Parameters:
    ///   - location: 打不开的仓库。
    ///   - reason: 路径不存在或服务器连不上。
    /// - Returns: 页面出现后发起并等待重试的任务。
    @discardableResult
    func showMissingRepository(
        _ location: RepositoryLocation,
        reason: MissingRepositoryView.Reason
    ) -> Task<Void, Never> {
        let page = NSHostingController(rootView: MissingRepositoryView(
            location: location,
            reason: reason,
            session: session,
            refresh: { [weak self] in
                guard let self else {
                    return
                }

                coordinator?.openRepository(at: location, from: self, inNewWindow: false)
            },
            close: { [weak self] in self?.showRepositories() }
        ))
        page.sizingOptions = [.minSize]

        showPage(page, title: location.name)

        // 打开失败时这一页在打开任务里换入，等那个任务交还打开请求后再重试
        return Task { [weak self] in
            await self?.retryMissingRepository()?.value
        }
    }

    /// 整个窗口换成一页：仓库丢失页或克隆进度页。会话与上一个仓库的连接一并交还，标题换成页面所指的仓库。
    ///
    /// - Parameters:
    ///   - page: 换入的页面。
    ///   - title: 窗口标题。
    func showPage(_ page: NSViewController, title: String) {
        let previous = session.repository
        session.close()

        if let previous {
            coordinator?.releaseConnection(previous)
        }

        showsManager = false
        outerSplit = nil
        overlayContent = nil
        workingCopySplit = nil
        historySplit = nil
        window?.title = title
        window?.representedURL = nil
        updateSubtitle()

        // 换入的页面先取当前内容尺寸，窗口不随新视图缩放
        if let size = window?.contentView?.frame.size {
            page.view.setFrameSize(size)
        }

        window?.contentViewController = page
        updateToolbarItems()
    }

    /// 窗口激活会立即刷新仓库状态；显示管理页时仓库保持后台频率。
    func windowDidBecomeKey(_: Notification) {
        session.setActive(!showsManager)
    }

    /// 窗口每次成为主窗口时，正显示丢失页就重试一次。
    func windowDidBecomeMain(_: Notification) {
        retryMissingRepository()
    }

    /// 后台窗口降为十秒轮询；App 或窗口失去前台时，按住 ⌥ 换出的快速操作复原。
    func windowDidResignKey(_: Notification) {
        session.setActive(false)
        updateQuickToolbarItems(option: false)
    }

    /// 关窗时取消该窗口的工作、释放引擎句柄，并从应用窗口集合中移除。
    func windowWillClose(_: Notification) {
        if let keyMonitor { NSEvent.removeMonitor(keyMonitor) }
        keyMonitor = nil
        autoFetch.stop()
        coordinator?.cancelOpening(in: self)
        let location = session.repository
        session.close(releasingHandle: true)
        coordinator?.removeWindow(self)
        if let location { coordinator?.releaseConnection(location) }
    }
}

// MARK: - Navigation

extension RepositoryWindowController {
    /// 当前主视图的内层分栏；单栏视图、仓库管理、丢失页与克隆进度页没有。
    var innerSplit: NSSplitViewController? {
        guard !showsManager else {
            return nil
        }

        let detail = overlayContent?.detail ?? outerSplit?.splitViewItems.last?.viewController
        return detail as? NSSplitViewController
    }

    /// 窗口里装着的正是要显示的历史提交列表与提交详情：主视图是历史而不是整页提交详情，当前版式下的历史分栏仍在窗口里。
    private var showsHistoryList: Bool {
        guard
            session.activeView == .history,
            !session.history.showsCommitPage,
            let historySplit,
            historySplit === innerSplit
        else {
            return false
        }

        return historySplit.splitView.autosaveName == innerSplitName(Self.historySplitName)
    }

    /// 丢失页所指的仓库；窗口没在显示丢失页时为 nil。
    var missingLocation: RepositoryLocation? {
        (window?.contentViewController as? NSHostingController<MissingRepositoryView>)?.rootView.location
    }

    /// 正显示丢失页时，静默地重新打开它所指的仓库。
    /// - Returns: 实际发起的重试任务。
    @discardableResult
    func retryMissingRepository() -> Task<Void, Never>? {
        guard let missingLocation else {
            return nil
        }

        return coordinator?.retryMissingRepository(missingLocation, in: self)
    }

    /// 体检在表单内部进行，只有成功的工作区才进入可用列表。
    @objc
    func addRemoteRepository() {
        presentDialog { close in
            AddRemoteRepositoryView(
                hosts: session.engine.hosts,
                transport: session.engine.transport,
                opened: { [weak self] repository, mount in
                    close()

                    guard let self else { return }

                    let destination = coordinator?.displayRepository(repository, from: self, inNewWindow: false)

                    // 选了挂载方式时，仓库打开后记下并挂载
                    if let mount {
                        destination?.session.mountAddedRepository(mount)
                    }
                },
                cancelled: close
            )
        }
    }

    /// 关闭仓库只回到管理界面，不关闭窗口或结束 App。
    @objc
    func closeRepository() {
        coordinator?.cancelOpening(in: self)
        let location = session.repository
        session.close()
        if let location { coordinator?.releaseConnection(location) }
        showRepositories()
    }

    /// 切换到工作区，⌘1 与侧边栏使用相同状态。
    @objc
    func showWorkingCopy() {
        guard session.repository != nil else {
            return
        }

        session.activeView = .workingCopy
        showsManager = false
        configureRepositoryView()
    }

    /// 切换到全部分支历史，⌘2 与侧边栏使用相同状态。
    @objc
    func showHistory() {
        guard session.repository != nil else {
            return
        }

        session.activeView = .history
        session.history.showsCommitPage = false
        session.history.selectedReference = nil
        showsManager = false
        configureRepositoryView()
    }

    /// 切换到储藏列表，⌘3 与侧边栏使用相同状态。
    @objc
    func showStashes() {
        guard session.repository != nil else {
            return
        }

        session.activeView = .stashes
        showsManager = false
        configureRepositoryView()
    }

    /// 切换到分支整理，⌘5 与侧边栏使用相同状态。
    @objc
    func showBranchesReview() {
        guard session.repository != nil else { return }
        session.activeView = .branchesReview
        showsManager = false
        configureRepositoryView()
    }

    /// ⌘0 选中当前 HEAD 并在侧边栏里显示出来，分离和未出生分支仍可定位。
    @objc
    func showHeadBranch() {
        guard session.repository != nil else { return }
        session.activeView = .history
        session.history.showsCommitPage = false
        session.history.reveal([session.status?.branch.head.map { "refs/heads/" + $0 } ?? "HEAD"])
        showsManager = false
        configureRepositoryView()
    }

    /// 双击详情保留提交选择，只替换内层分栏。
    func showCommitPage() {
        session.history.showsCommitPage = true
        configureRepositoryView()
    }

    /// 全局 Activity 窗口由应用统一持有。
    @objc
    func showActivity() { coordinator?.showActivity() }
}

// MARK: - Private

extension RepositoryWindowController {
    /// 恢复的窗口位置必须有一半以上落在某个屏幕内，且尺寸不超过该屏幕；否则视为恢复失败。
    static func isUsable(_ frame: NSRect, in screens: [NSRect]) -> Bool {
        screens.contains { screen in
            let visible = frame.intersection(screen)
            return frame.width <= screen.width && frame.height <= screen.height
                && visible.width * visible.height >= frame.width * frame.height / 2
        }
    }

    /// 分栏宽度记录里每一栏都至少 1 pt 宽才沿用；各栏都不可折叠，零宽或无法读取的记录只会来自损坏的保存值。
    static func isUsable(splitFrames: [Any]) -> Bool {
        !splitFrames.isEmpty && splitFrames.allSatisfy { frame in
            // 每条记录形如 “x, y, 宽, 高, 折叠, 隐藏”。
            let fields = (frame as? String)?.split(separator: ",") ?? []
            let width = fields.count > 2 ? Double(fields[2].trimmingCharacters(in: .whitespaces)) : nil

            return (width ?? 0) >= 1
        }
    }

    /// 分栏按名称恢复宽度；记录不可用时视为恢复失败，先清除记录，由调用方按默认宽度建立。
    static func setAutosaveName(_ name: String, of split: NSSplitViewController) {
        let key = splitFramesKey(name)

        if let frames = UserDefaults.standard.array(forKey: key), !isUsable(splitFrames: frames) {
            UserDefaults.standard.removeObject(forKey: key)
        }

        split.splitView.autosaveName = name
    }

    /// 恢复上次的位置和尺寸；记录缺失或已不在任何屏幕内时回到默认尺寸并居中。
    private func restoreFrame() {
        guard let window else {
            return
        }

        // 内容控制器装入后再设初始尺寸，避免 SwiftUI 的理想尺寸覆盖窗口默认值。
        window.setContentSize(Self.defaultContentSize)
        let restored = window.setFrameUsingName(Self.frameName)

        if !restored || !Self.isUsable(window.frame, in: NSScreen.screens.map(\.visibleFrame)) {
            window.setContentSize(Self.defaultContentSize)
            window.center()
        }

        window.setFrameAutosaveName(Self.frameName)
    }

    /// 写入、刷新与连接状态异步变化后重新校验工具栏，结束的操作立即恢复按钮。
    private func observeToolbarState() {
        withObservationTracking {
            for action in [
                #selector(fetch), #selector(pull), #selector(push), #selector(sync),
                #selector(merge), #selector(rebase), #selector(refreshRepository),
                #selector(applyStash), #selector(saveStash), #selector(createBranch),
                #selector(forcePushWithLease), #selector(pushRevision),
                #selector(revealInFinder),
            ] {
                _ = validateUserInterfaceItem(NSMenuItem(title: "", action: action, keyEquivalent: ""))
            }
        } onChange: { [weak self] in
            // 变更通知早于新值写入，下一轮主线程再校验并重新订阅。
            Task { @MainActor in
                self?.window?.toolbar?.validateVisibleItems()
                self?.observeToolbarState()
            }
        }
    }

    /// 连接状态变化后通知应用，App 图标上的指示灯随所有窗口的连接状态亮灭。
    private func observeConnectionState() {
        withObservationTracking {
            _ = session.connectionState
        } onChange: { [weak self] in
            // 变更通知早于新值写入，下一轮主线程再通知并重新订阅。
            Task { @MainActor in
                self?.coordinator?.connectionStateChanged()
                self?.observeConnectionState()
            }
        }
    }

    /// 整页进度出现或消失时，正在显示的工作区换成进度或换回文件列表与详情。
    private func observeWorkspaceProgress() {
        withObservationTracking {
            _ = session.workspaceProgress
        } onChange: { [weak self] in
            // 变更通知早于新值写入，下一轮主线程再比较并重新订阅；进度文字更新时不重建
            Task { @MainActor [weak self] in
                guard let self else { return }

                let showsProgress = session.workspaceProgress != nil

                if
                    !showsManager,
                    session.activeView == .workingCopy,
                    showsProgress == (workingCopySplit != nil)
                {
                    configureRepositoryView()
                }

                observeWorkspaceProgress()
            }
        }
    }

    /// 本窗口的修饰键、提交快捷键和工具栏状态使用同一事件源。
    private func configureWorkingCopyKeys() {
        keyMonitor = NSEvent.addLocalMonitorForEvents(matching: [.keyDown, .flagsChanged]) { [weak self] event in
            let handled = MainActor.assumeIsolated {
                // 主窗口的同步按钮随 ⌥ 换成快速操作，与当前视图无关
                if event.type == .flagsChanged, let self, NSApp.keyWindow === self.window {
                    self.updateQuickToolbarItems(option: event.modifierFlags.contains(.option))
                }

                return self?.handleWorkingCopyKey(event) ?? false
            }

            return handled ? nil : event
        }
    }

    /// 工作区处于前台时处理按键：回车键提交或继续进行中的操作；返回事件是否已处理。
    private func handleWorkingCopyKey(_ event: NSEvent) -> Bool {
        guard
            event.type == .keyDown,
            NSApp.keyWindow === window, !showsManager,
            session.activeView == .workingCopy,
            window?.attachedSheet == nil
        else { return false }

        let flags = event.modifierFlags.intersection([.command, .option, .control, .shift])

        // 主键盘回车需要 ⌘ 或 ⌘⌥，小键盘回车不带修饰键；只在编辑提交信息或按住 ⌥ 时生效。
        let enter = event.keyCode == 36 && (flags == .command || flags == [.command, .option])
            || event.keyCode == 76 && flags.isEmpty
        guard enter, session.isEditingCommitMessage || flags.contains(.option) else { return false }

        // 快速修补在确认前捕获最近信息，取消确认不会覆盖原来的普通草稿。
        let quick = flags.contains(.option) && !session.isEditingCommitMessage && !session.amend
        if quick { session.setAmend(true) }

        // 提交区隐藏时不继续：还有未解决冲突，或交互式变基尚未开始
        if session.continuesSequence, session.showsCommitArea, session.canWrite {
            session.continueSequence()
        } else if session.canCommit {
            session.commit()
        } else {
            NSSound.beep()
        }

        if quick { session.setAmend(false) }
        return true
    }

    /// 仓库主视图切换没有转场；各视图分别保存分栏的尺寸，常规版式与极窄版式也各存一份。
    ///
    /// 历史里换范围时沿用已装上的提交列表与详情，只换其中的数据：重建分栏要在主线程上排版整个列表，点下的一行要等它排完才显示为选中。
    func configureRepositoryView() {
        guard let repository = session.repository else {
            return
        }

        window?.title = repository.name
        updateSubtitle()
        window?.representedURL = repository.localURL

        let fitting = fittingLayout

        // 常规版式的显隐不被极窄版式的临时浮层覆盖。
        if layout == .regular, hasRepositoryContent {
            regularSidebarShown = isSidebarShown
        }

        if fitting == layout, showsHistoryList {
            didChangeView()
            return
        }

        // 常规版式的分栏换下之前，记下回到常规版式后要放回的宽度
        if fitting == .narrow, layout == .regular {
            rememberRegularSplitWidths()
        }

        layout = fitting

        let detail = makeDetailView()

        // 装入时按默认宽度定位分隔线，不算使用者定下的宽度
        isArrangingSplits = true

        installRepositoryContent(detail: detail)

        positionInnerSplitIfNeeded()
        isArrangingSplits = false

        settleRegularSplitWidths()
        didChangeView()
    }

    /// 仓库窗口的侧边栏，两种呈现方式共用导航与操作。
    func makeSidebarView() -> RepositorySidebarView {
        RepositorySidebarView(
            session: session,
            selectionChanged: { [weak self] in self?.configureRepositoryView() },
            openTerminal: { [weak self] in self?.openInTerminal() },
            revealFinder: { [weak self] in self?.revealInFinder() },
            copyPath: { [weak self] in self?.copyPath() },
            request: { [weak self] in self?.presentRepositoryAction($0) },
            showActivity: { [weak self] in self?.showActivity() },
            isSidebarVisible: { [weak self] in self?.isSidebarShown ?? false }
        )
    }

    /// 首次使用或恢复失败后内层分栏第一栏的尺寸，此后交给 NSSplitView 的 autosave 恢复；
    /// 分栏放进窗口之后才定位，否则列表会被压到分栏项的最小尺寸。
    ///
    /// 常规版式里工作区的列表宽 400 pt，历史、文件历史、储藏、Reflog 与 Pull Requests 的列表宽 320 pt，
    /// Branches Review 的列表宽 420 pt；极窄版式里列表与详情各占一半的高度。
    private func positionInnerSplitIfNeeded() {
        guard
            let split = innerSplit, let name = split.splitView.autosaveName,
            UserDefaults.standard.object(forKey: Self.splitFramesKey(name)) == nil
        else {
            return
        }

        if layout == .narrow {
            split.splitView.setPosition(split.splitView.bounds.height / 2, ofDividerAt: 0)
            return
        }

        let width: CGFloat? =
            switch session.activeView {
            case .workingCopy: 400
            case .history, .fileHistory, .stashes, .reflog, .pullRequests: 320
            case .branchesReview: 420
            default: nil
            }

        if let width {
            split.splitView.setPosition(width, ofDividerAt: 0)
        }
    }

    /// 当前主视图的内容：工作区、历史与文件历史记下各自的内层分栏，其余视图清掉它们；工作区有整页进度时换成进度，不记分栏。
    private func makeDetailView() -> NSViewController {
        switch session.activeView {
        case .workingCopy:
            historySplit = nil

            // 占用工作区的写操作执行期间，文件列表与详情整块换成进度
            if session.workspaceProgress != nil {
                workingCopySplit = nil

                let progress = NSHostingController(rootView: WorkspaceProgressView(session: session))
                progress.sizingOptions = [.minSize]
                return progress
            }

            let split = makeWorkingCopySplit()
            workingCopySplit = split
            return split

        case .history:
            workingCopySplit = nil
            let split = makeHistorySplit()
            historySplit = split
            return split

        case .stashes:
            workingCopySplit = nil
            historySplit = nil
            return makeStashSplit()

        case .reflog:
            workingCopySplit = nil
            historySplit = nil
            return makeReflogSplit()

        case .fileHistory:
            workingCopySplit = nil
            let split = makeFileHistorySplit()
            historySplit = split
            return split

        case .fileContent:
            workingCopySplit = nil
            historySplit = nil
            return makeFileContentView()

        case .remote:
            workingCopySplit = nil
            historySplit = nil
            return makeRemoteDetailView()

        case .branchesReview:
            workingCopySplit = nil
            historySplit = nil
            return makeBranchesReviewSplit()

        case .pullRequests:
            workingCopySplit = nil
            historySplit = nil
            return makePullRequestsSplit()

        case .settings:
            workingCopySplit = nil
            historySplit = nil
            return makeRepositorySettingsView()

        case .submodule:
            workingCopySplit = nil
            historySplit = nil
            return makeSubmoduleDetailView()

        case .worktree:
            workingCopySplit = nil
            historySplit = nil
            return makeWorktreeDetailView()
        }
    }

    /// 工作区的文件列表与 Diff 详情分栏，尺寸按工作区单独保存。
    private func makeWorkingCopySplit() -> NSSplitViewController {
        let split = makeInnerSplit(name: "Spooky.WorkingCopy")

        // 窗口与分栏决定内容尺寸，HostingController 只提供最小内容约束。
        let list = NSHostingController(rootView: WorkingCopyListView(session: session))
        list.sizingOptions = [.minSize]
        let listItem = NSSplitViewItem(contentListWithViewController: list)
        listItem.holdingPriority = .init(475)
        listItem.canCollapse = false

        // 列表不延伸到工具栏下面，免得列表的底色与分隔线穿过工具栏上的项
        listItem.allowsFullHeightLayout = false

        // 常规版式里选中的是冲突文件时，右栏一开始就放宽到冲突向导的最小宽度
        let fileDetail = NSHostingController(rootView: WorkingCopyDetailView(session: session))
        fileDetail.sizingOptions = [.minSize]
        let detailItem = NSSplitViewItem(viewController: fileDetail)
        detailItem.holdingPriority = .init(470)

        if showsConflictWizard, layout == .regular {
            detailItem.minimumThickness = Self.conflictWizardMinimumWidth
        }

        split.addSplitViewItem(listItem)
        split.addSplitViewItem(detailItem)
        return split
    }

    /// 历史的提交列表与提交详情分栏；整页提交详情换成文件列表与补丁，两种布局分别保存尺寸。
    private func makeHistorySplit() -> NSSplitViewController {
        let split = makeInnerSplit(name: session.history.showsCommitPage ? "Spooky.Commit" : Self.historySplitName)

        let list: NSViewController
        let content: NSViewController

        if session.history.showsCommitPage {
            let controller = NSHostingController(
                rootView: CommitFileListView(session: session, history: session.history)
            )
            controller.sizingOptions = [.minSize]
            list = controller

            let diff = NSHostingController(rootView: CommitPageDiffView(history: session.history, themes: session.engine.themes))
            diff.sizingOptions = [.minSize]
            content = diff
        } else {
            let controller = NSHostingController(
                rootView: HistoryListView(
                    session: session,
                    createBranch: { [weak self] in
                        self?
                            .presentRepositoryAction(
                                RepositoryActionRequest(kind: .create, reference: $0)
                            )
                    },
                    openCommit: { [weak self] in self?.showCommitPage() }
                )
            )
            controller.sizingOptions = [.minSize]
            list = controller

            let detail = NSHostingController(rootView: CommitDetailView(history: session.history, session: session))
            detail.sizingOptions = [.minSize]
            content = detail
        }

        let listItem = NSSplitViewItem(contentListWithViewController: list)
        listItem.minimumThickness = listMinimumThickness(300)
        listItem.holdingPriority = .init(475)
        listItem.canCollapse = false

        // 列表不延伸到工具栏下面，免得列表的底色与分隔线穿过工具栏上的项
        listItem.allowsFullHeightLayout = false

        let contentItem = NSSplitViewItem(viewController: content)
        contentItem.holdingPriority = .init(470)
        contentItem.canCollapse = false

        split.addSplitViewItem(listItem)
        split.addSplitViewItem(contentItem)
        return split
    }

    /// 仓库视图的侧边栏可收起，仓库管理的侧边栏不可收起，最小宽度 200 pt，宽度按视图保存并在仓库间共用。
    ///
    /// - Parameters:
    ///   - sidebar: 侧边栏。
    ///   - detail: 详情区。
    ///   - name: 记下分栏宽度的 autosave 名称。
    ///   - sidebarWidth: 还没有记下宽度或记录不可用时侧边栏的宽度。
    func installOuterSplit(
        sidebar: NSViewController,
        detail: NSViewController,
        name: String,
        sidebarWidth: CGFloat
    ) {
        let split: NSSplitViewController

        // 仓库内切换只替换详情，保留侧边栏的展开状态、选择与键盘焦点。
        if
            name == Self.repositorySplitName, let existing = outerSplit,
            existing.splitView.autosaveName == name, existing.splitViewItems.count == 2
        {
            split = existing
            split.removeSplitViewItem(split.splitViewItems[1])
        } else {
            split = NSSplitViewController()
            split.splitView.isVertical = true
            split.splitView.dividerStyle = .thin
            Self.setAutosaveName(name, of: split)

            let sidebarItem = NSSplitViewItem(sidebarWithViewController: sidebar)

            // 留足空间容纳标题栏左侧的窗口按钮、侧边栏开关与书签按钮，避免被挤进溢出菜单
            sidebarItem.minimumThickness = 200

            // 只有仓库视图的侧边栏允许收起；仓库管理的书签列表始终显示
            sidebarItem.canCollapse = name == Self.repositorySplitName
            sidebarItem.holdingPriority = .init(485)
            sidebarItem.titlebarSeparatorStyle = .none
            split.addSplitViewItem(sidebarItem)
        }

        let detailItem = NSSplitViewItem(viewController: detail)
        detailItem.holdingPriority = .init(480)
        detailItem.titlebarSeparatorStyle = .line

        split.addSplitViewItem(detailItem)

        outerSplit = split
        overlayContent = nil
        install(split)

        // 首次使用或恢复失败后侧边栏取给定的宽度，此后交给 NSSplitView 的 autosave 恢复。
        if
            !split.splitViewItems[0].isCollapsed,
            UserDefaults.standard.object(forKey: Self.splitFramesKey(name)) == nil
        {
            split.splitView.setPosition(sidebarWidth, ofDividerAt: 0)
        }

        // AppKit 装入窗口时会恢复分栏，在它之后应用本窗口的显隐，避免覆盖迁移前的状态。
        if
            name == Self.repositorySplitName,
            let shown = regularSidebarShown,
            split.splitViewItems[0].isCollapsed == shown
        {
            let sidebarItem = split.splitViewItems[0]

            // 浮层回到固定分栏时，刚安装的侧边栏可能已被 AppKit 选为第一响应者。收起前先安置焦点。
            if !shown, currentFocusedView?.isDescendant(of: sidebarItem.viewController.view) ?? false {
                focusPrimaryContent()
            }

            sidebarItem.isCollapsed = !shown
        }

        // 换了外层分栏后，工具栏的侧边栏分隔符改跟新的分隔线
        trackSidebar(of: split)
    }
}
