import AppKit
import os
import SpookyDomain
import SpookyMacAdapters
import SpookyServices
import SwiftUI

// MARK: - SpookyApplicationController

/// 管理窗口身份、打开请求和应用级菜单；Git 参数只在核心库中构造。
@MainActor
final class SpookyApplicationController: NSObject, NSApplicationDelegate, NSMenuDelegate {
    /// 退出时等待任务结束的上限，取消确认最长需要远端的宽限期与通道关闭时间。
    private static let terminationGrace = Duration.seconds(10)

    /// 退出收尾的日志：宽限期先到时说明仍有任务未结束。
    private nonisolated static let logger = Logger(subsystem: "com.rakuyo.spooky", category: "SpookyApplicationController")

    /// 由本应用打开的窗口共用的仓库服务。
    let engine: SpookyEngine

    /// 跨窗口共享的仓库书签。
    let bookmarks: RepositoryBookmarks

    /// View › Sidebar 主菜单的生成者，与侧边栏底栏共用跨平台陈旧阈值配置。
    let sidebarSettingsMenu: SidebarViewSettingsMenu

    /// 打开的仓库登记进系统的最近文稿，Dock 菜单据此列出最近的仓库。
    let recentDocuments: RecentRepositoryDocuments

    /// 在后台进行的克隆，工具栏的 Clone 项与仓库管理共用。
    let clones: CloneActivities

    /// 应用持有的主窗口控制器。
    private(set) var windows: [RepositoryWindowController] = []

    /// 单例设置窗口。
    private(set) var settingsWindow: SettingsWindowController?

    /// 跨仓库共用的 Activity 窗口。
    private var activityWindow: ActivityWindowController?

    /// Dock、⌘Tab 与访达中的 App 图标：显示所选的一组，跟随 “图标与小组件样式”，连着服务器时指示灯亮起。
    let appIconController = AppIconController()

    /// 正在退出时先回收自己的 SSH 主连接。
    private var isTerminating = false

    /// 启动中交来的链接与文件：`applicationWillFinishLaunching` 起收集，启动收尾时处理；nil 表示不在启动中。
    private var launchURLs: [URL]?

    /// 每个打开动作独立取消，避免旧目录的检查覆盖新选择。
    private var openingTasks: [UUID: Task<Void, Never>] = [:]

    /// 仓库管理的拖入验证任务，以及从 Finder 或 Dock 打开文件夹时的仓库检查。
    var addingTasks: [UUID: Task<Void, Never>] = [:]

    /// 仓库管理与最近克隆里进行中的 Show in Finder 流程：按服务器仓库计数，交还连接时跳过它们。
    var finderFlows: [RepositoryLocation: Int] = [:]

    /// 克隆完成后在后台进行的首次挂载任务，按仓库位置索引，便于退出或测试确定性等待。
    var cloneMountTasks: [RepositoryLocation: Task<Void, Never>] = [:]

    /// 克隆完成后首次挂载的测试注入与任务代次状态。
    var cloneMountState = CloneMountState()

    /// 偏好重置或清空流程是否正在执行中（含等待用户确认期间），防止菜单重入并发执行。
    var isPreferencesResetInProgress = false

    /// 当前响应菜单动作的仓库窗口。
    var activeWindow: RepositoryWindowController? {
        (NSApp.keyWindow?.windowController as? RepositoryWindowController)
            ?? (NSApp.mainWindow?.windowController as? RepositoryWindowController)
    }

    /// 注入持久化端口、书签、最近文稿的登记与文件监听端口，测试与应用使用同一打开规则。
    ///
    /// - Parameters:
    ///   - persistence: 可选外部注入的跨平台持久化端口；为 nil 时由引擎决定。
    ///   - bookmarks: 可选外部注入的仓库书签；为 nil 时共用引擎书签。
    ///   - recentDocuments: 系统最近文稿的登记；为 nil 时锚定在持久化数据目录下的 `Locations/`。
    ///   - fileWatcher: 本机工作区文件事件监听端口，默认使用 Rust 实现。
    init(
        persistence: (any PersistencePort)? = nil,
        bookmarks: RepositoryBookmarks? = nil,
        recentDocuments: RecentRepositoryDocuments? = nil,
        fileWatcher: any FileWatcherPort = RustFileWatcher()
    ) {
        OSLogDiagnostics.installRustSink()
        let engine = SpookyEngine(
            persistence: persistence,
            bookmarks: bookmarks,
            fileWatcher: fileWatcher,
            hostInteraction: HostInteractionAdapter.live()
        )
        let resolvedBookmarks = bookmarks ?? engine.bookmarks
        self.engine = engine
        self.bookmarks = resolvedBookmarks
        sidebarSettingsMenu = SidebarViewSettingsMenu(defaults: .standard, appSettings: engine.appSettings)
        self.recentDocuments = recentDocuments ?? RecentRepositoryDocuments.live(
            in: engine.persistence.applicationSupportDirectory.appending(path: "Locations", directoryHint: .isDirectory)
        )
        clones = CloneActivities(bookmarks: resolvedBookmarks, hosts: engine.hosts)
        super.init()

        clones.onFinished = { [weak self] activity in
            self?.handleFinishedClone(activity)
        }

        engine.onDidSyncAfterPersistenceFlush = { [weak self] in
            self?.syncWindowStoresAfterPersistenceFlush()
        }
    }

    /// 经链接或文件启动时，系统在启动完成之前交来它们；先存下，等外观与 Git 程序都就绪后再处理。
    ///
    /// 主菜单在这里建好：启动过程中 AppKit 按它补进系统项，如标签页、听写、表情与符号，以及 ⌥ 替换的退出与关闭全部。
    func applicationWillFinishLaunching(_: Notification) {
        launchURLs = []
        configureMenu()
    }

    /// 启动总是进入仓库管理，不以 shell 当前目录作为仓库。
    func applicationDidFinishLaunching(_: Notification) {
        UserDefaults.standard.register(defaults: [
            "cleanRefNames": true,
            "checkoutCreatedBranch": false,
        ])

        // 写入缺少或无法加载的主题预设，保留用户已经编辑的主题。
        try? engine.themes.installDefaultThemes()

        // 窗口创建前应用保存的外观，第一帧就使用所选的浅色或深色。
        AppAppearance.current.apply()

        // 打开仓库前交出所选的 Git 程序、自定义变量与 SSH agent；登录 shell 的变量在后台读取。
        engine.executionPreferences.start()

        // 打开仓库前交出由账号令牌回答凭据的 HTTPS 地址，账号或手动关联变化后随之更新
        engine.credentials.start(transport: engine.transport)

        // Activity 的 Remote 记录存在 Application Support 下：在后台读回上次运行留下的记录，之后定时删掉 7 天前的
        engine.activities.startSaving(
            in: engine.persistence.applicationSupportDirectory.appending(path: "Activity", directoryHint: .isDirectory)
        )

        // Repository 页增减计数的基准存在同一处，每个仓库一个文件，退出再打开后接着比
        engine.activities.baselineArchive = ActivityBaselineArchive(
            directory: engine.persistence.applicationSupportDirectory.appending(
                path: "Baselines",
                directoryHint: .isDirectory
            )
        )

        appIconController.start()

        // 通知授权在启动时以 provisional 申请，系统不弹询问
        SystemNotifications.shared.requestAuthorization()

        // 补上 What's New 的已读记录，决定这次启动是否在侧边栏显示新功能卡片
        WhatsNewState.shared.start()

        // 先处理启动时交来的链接与文件，再按偏好显示启动窗口或仓库管理
        finishLaunchOpenings()
        NSApp.activate(ignoringOtherApps: true)

        // 窗口与菜单就绪后启动更新器，按计划检查与手动检查都由它负责
        UpdateController.shared.start()

        // 上次运行崩溃过时，按设置询问或直接打开预填的问题页
        CrashReporter.checkOnLaunch()
    }

    /// 关闭仓库或最后一个窗口都不退出应用。
    func applicationShouldTerminateAfterLastWindowClosed(_: NSApplication) -> Bool {
        false
    }

    /// 点击 Dock 图标时恢复一个可用的管理窗口。
    func applicationShouldHandleReopen(_: NSApplication, hasVisibleWindows flag: Bool) -> Bool {
        if !flag {
            newWindow()
        }

        return true
    }

    /// 新开一个显示仓库管理的窗口；系统设置 “打开文稿时首选标签页” 为 “始终” 时，它成为当前窗口里的一个标签页。
    @objc
    func newWindow() {
        let controller = makeWindow()
        controller.showWindow(nil)
        controller.window?.makeKeyAndOrderFront(nil)
    }

    /// ⌘O 的目录面板：单独的模态面板，不挂在窗口上；选好之后与从 Finder 打开文件夹相同，取消不改变当前仓库。
    @objc
    func openRepositoryPanel() {
        let panel = NSOpenPanel()
        panel.canChooseDirectories = true
        panel.canChooseFiles = false
        panel.allowsMultipleSelection = false
        panel.canCreateDirectories = false
        panel.prompt = AppLocalization.text("repositories.panel.prompt")

        guard panel.runModal() == .OK, let url = panel.url else {
            return
        }

        openFolders([url])
    }

    /// 仓库管理始终可进入，没有可用窗口时创建一个管理窗口。
    @objc
    func showRepositoryManager() {
        let controller = activeWindow ?? makeWindow()
        controller.showRepositories()
        controller.showWindow(nil)
        controller.window?.makeKeyAndOrderFront(nil)
    }

    /// 添加服务器仓库是管理页与 File 菜单共用的 sheet。
    @objc
    func addRemoteRepository() {
        let controller = activeWindow ?? makeWindow()
        controller.showWindow(nil)
        controller.addRemoteRepository()
    }

    /// 系统交来的链接与本机文件；启动中交来的先存下，由 `finishLaunchOpenings()` 处理。
    func application(_: NSApplication, open urls: [URL]) {
        guard launchURLs == nil else {
            launchURLs?.append(contentsOf: urls)
            return
        }

        openURLs(urls)
    }

    /// 处理启动中交来的链接与文件，再显示第一个窗口：系统已恢复窗口，或链接与文件已经开出窗口时不另开。
    ///
    /// 文件的处理可能先询问（主题同名、文件夹不是仓库），等询问与打开结束后再决定。
    func finishLaunchOpenings() {
        let openings = openURLs(launchURLs ?? [])
        launchURLs = nil

        guard !openings.isEmpty else {
            openInitialWindow()
            return
        }

        Task {
            for opening in openings {
                await opening.value
            }

            guard !isTerminating else {
                return
            }

            openInitialWindow()
        }
    }

    /// 打开 `spooky://` 与 github.com 的 “Open with Desktop” 链接：打开仓库与视图，或弹出克隆对话框；
    /// 不认识或不可信的链接只显示错误。从 Finder 打开或拖到 Dock 图标上的本机文件交给 `openFiles(_:)`。
    ///
    /// - Returns: 打开文件的任务；它们结束前可能还没有开出窗口。
    @discardableResult
    func openURLs(_ urls: [URL]) -> [Task<Void, Never>] {
        let files = urls.filter(\.isFileURL)
        let openings = files.isEmpty ? [] : openFiles(files)

        for url in urls where !url.isFileURL {
            openExternalURL(url)
        }

        return openings
    }

    /// File › Clone Git Repository…：在前台的仓库窗口弹出克隆对话框，没有窗口时先开一个。
    @objc
    func cloneRepository() {
        let controller = activeWindow ?? makeWindow()
        controller.showWindow(nil)
        controller.presentClone()
    }

    /// ⌘, 始终打开同一个设置窗口。
    @objc
    func showSettings() {
        if settingsWindow == nil { settingsWindow = SettingsWindowController(engine: engine) }
        settingsWindow?.showWindow(nil)
        settingsWindow?.window?.makeKeyAndOrderFront(nil)
    }

    /// Activity 保持单例，关闭仓库后仍能查看完成日志。
    @objc
    func showActivity() {
        if activityWindow == nil { activityWindow = ActivityWindowController(activities: engine.activities) }
        activityWindow?.showWindow(nil)
        activityWindow?.window?.makeKeyAndOrderFront(nil)
    }

    /// 退出前先保护尚未落盘的持久化更改，再等待自己创建的进程和中继清理完成，不影响用户 SSH 会话。
    func applicationShouldTerminate(_ sender: NSApplication) -> NSApplication.TerminateReply {
        guard !isTerminating else { return .terminateNow }

        let canProceed = shouldProceedWithTerminationForPendingPersistence { outcome, hasRemainingPendingWrites in
            Self.presentPendingPersistenceTerminationAlert(
                outcome: outcome,
                hasRemainingPendingWrites: hasRemainingPendingWrites,
                allowsRetry: !isAwaitingPreferencesResetDecision
            )
        }

        guard canProceed else {
            return .terminateCancel
        }

        isTerminating = true
        let pending = Array(openingTasks.values) + Array(addingTasks.values)
            + Array(cloneMountTasks.values)
            + [bookmarks.stopValidation()].compactMap { $0 }
        let sessions = windows.map(\.session)
        TerminalLauncher.cleanup()

        for task in pending {
            task.cancel()
        }

        // 排着的写操作不再轮到；执行中的随下面各窗口的收尾取消并等待
        engine.writeQueue.cancelAllPending()

        let transport = engine.transport

        Task {
            // 先取消并等待各窗口的读取、写入和子进程结束，再关闭专属主连接；超过宽限期也会退出。
            await withTaskGroup(of: Bool.self) { group in
                group.addTask {
                    await withTaskGroup(of: Void.self) { shutdown in
                        for session in sessions {
                            shutdown.addTask { await session.shutdown() }
                        }

                        for task in pending {
                            shutdown.addTask { await task.value }
                        }
                    }

                    return true
                }

                group.addTask {
                    try? await Task.sleep(for: Self.terminationGrace)
                    return false
                }

                // 宽限期先到时照常退出，留下记录便于排查未结束的读取、写入或子进程
                if let finished = await group.next(), !finished {
                    Self.logger.error("退出等待超过宽限期，仍有任务未结束")
                }

                group.cancelAll()
            }

            await transport.close()
            sender.reply(toApplicationShouldTerminate: true)
        }

        return .terminateLater
    }

    /// 回到应用时尝试冲刷尚未落盘的持久化变更、读回外部的主题文件变化，并刷新显示仓库的主窗口。
    func applicationDidBecomeActive(_: Notification) {
        engine.flushPendingPersistenceIfNeeded()
        engine.themes.reload()

        for controller in windows {
            controller.session.setActive((controller.window?.isKeyWindow ?? false) && !controller.showsManager)
        }
    }

    /// 应用退到后台统一降低远端轮询频率。
    func applicationDidResignActive(_: Notification) {
        for controller in windows { controller.session.setActive(false) }
    }
}

// MARK: - Window Coordination

extension SpookyApplicationController {
    /// 删除关闭窗口的强引用，不影响其它窗口。
    func removeWindow(_ controller: RepositoryWindowController) {
        windows.removeAll { $0 === controller }

        // 关掉的窗口可能是最后一个连着服务器的窗口。
        connectionStateChanged()
    }

    /// 窗口的连接状态变化或窗口关闭后，按是否还有连着的服务器仓库点亮或熄灭 App 图标上的指示灯。
    func connectionStateChanged() {
        appIconController.isConnected = windows.contains { $0.session.connectionState == .connected }
    }

    /// 一个窗口完成写入后，显示同一仓库的其它窗口完整刷新，避免各窗口状态不一致。
    func repositoryChanged(_ location: RepositoryLocation, by source: RepositoryWindowController) {
        // 同一仓库的工作树共用引用、储藏与配置，一个写入后显示其它工作树的窗口同样刷新
        let worktrees = Set(source.session.worktrees.items.map(\.path))

        for controller in windows where controller !== source {
            guard let repository = controller.session.repository else { continue }

            if repository == location || (repository.host == location.host && worktrees.contains(repository.path)) {
                controller.session.refresh(full: true)
            }
        }
    }

    /// 最后一个持有仓库的窗口关闭后，回收专属主连接和会话临时目录；Show in Finder 的流程还在用时不回收。
    func releaseConnection(_ location: RepositoryLocation) {
        guard
            location.host != nil,
            !windows.contains(where: { $0.session.repository == location }),
            finderFlows[location] == nil,
            let remote = engine.transport.connection(for: location)
        else { return }

        Task { await remote.close() }
    }
}

// MARK: - Repository Opening

extension SpookyApplicationController {
    /// 解析并分发单条外部链接（`spooky://` 或 GitHub Desktop）；无效链接弹出提示窗口。
    private func openExternalURL(_ url: URL) {
        let request: SpookyURL

        do {
            request = try SpookyURL.parse(url)
        } catch {
            // 链接不是从哪个窗口发起的，提示是应用级的模态窗口
            DialogWindow.present(on: nil) { Self.invalidLinkNotice(for: url, close: $0) }
            return
        }

        switch request {
        case .open(let location, let destination):
            // 一个窗口都没有时先开一个，打开中的状态与服务器的询问显示在里面，打开后仓库也显示在这里
            let source = activeWindow ?? (windows.isEmpty ? makeWindow() : nil)
            source?.showWindow(nil)

            openRepository(at: location, from: source, inNewWindow: false, showing: destination)

        case .clone(let remote):
            let controller = activeWindow ?? makeWindow()
            controller.showWindow(nil)
            controller.presentClone(url: remote)
        }
    }

    /// 验证后按规范根路径去重；显式新窗口打开跳过去重。
    ///
    /// - Parameters:
    ///   - destination: 打开后切到的视图；nil 时显示仓库保存的视图状态。
    ///   - staysInSource: 后退、前进与窗口恢复在发起窗口里打开，不改用已显示这个仓库的其它窗口。
    ///   - localLocation: 克隆完成后直接打开时选定的远端挂载方式；打开后立即触发首次挂载。
    /// - Returns: 验证与打开的任务，结束时仓库或打开失败的说明已经显示；仓库还在克隆、直接显示进度时为 nil。
    @discardableResult
    func openRepository(
        at location: RepositoryLocation,
        from source: RepositoryWindowController?,
        inNewWindow: Bool,
        showing destination: RepositoryDestination? = nil,
        staysInSource: Bool = false,
        mountedAs localLocation: ServerLocalLocation? = nil
    ) -> Task<Void, Never>? {
        if let source {
            cancelOpening(in: source)
        }

        // 还没有克隆完的仓库显示克隆进度，完成后由进度页打开
        if let activity = clones.unfinished(at: location) {
            let destination = (inNewWindow ? nil : source).flatMap { source in windows.first { $0 === source } }
                ?? makeWindow()

            destination.showWindow(nil)
            destination.showCloneProgress(activity)
            return nil
        }

        let request = UUID()
        source?.openingRequest = request
        source?.session.isOpening = true

        let task = Task { [weak self, weak source] in
            guard let self else {
                return
            }

            defer {
                self.openingTasks[request] = nil

                if source?.openingRequest == request {
                    source?.openingRequest = nil
                    source?.session.isOpening = false
                }
            }

            await performOpenRepository(
                at: location,
                from: source,
                inNewWindow: inNewWindow,
                showing: destination,
                staysInSource: staysInSource,
                mountedAs: localLocation
            )
        }

        openingTasks[request] = task
        return task
    }

    /// 验证并打开仓库，克隆后直接打开时一并触发首次挂载；失败时标记缺失或展示错误提示。
    private func performOpenRepository(
        at location: RepositoryLocation,
        from source: RepositoryWindowController?,
        inNewWindow: Bool,
        showing destination: RepositoryDestination?,
        staysInSource: Bool,
        mountedAs localLocation: ServerLocalLocation?
    ) async {
        do {
            let repository = try await engine.hosts.verify(location)
            let addsBookmark = await addsBookmark(opening: location, verifiedAs: repository)
            try Task.checkCancellation()

            // 书签指向子目录或符号链接时改指向工作区根目录，不另建一个书签；书签存储异常不阻塞打开仓库
            _ = try? bookmarks.relocate(location, to: repository)

            let destinationWindow = displayRepository(
                repository,
                from: source,
                inNewWindow: inNewWindow,
                showing: destination,
                staysInSource: staysInSource,
                bookmarking: addsBookmark
            )

            // 克隆完成后直接打开仓库时，若已选定远端挂载方式则由新会话立即挂载
            if let localLocation {
                destinationWindow.session.mountAddedRepository(localLocation)
            }
        } catch {
            guard !Task.isCancelled else {
                return
            }

            bookmarks.markMissing(location, directoryGone: RepositoryManagerController.isDirectoryGone(error))
            showOpeningFailure(error, at: location, from: source, inNewWindow: inNewWindow)
        }
    }

    /// 已验证的本机和远端仓库共用窗口去重规则；显式新窗口不并进已有的标签组。
    ///
    /// - Parameters:
    ///   - view: 显示后切到的视图；nil 时显示仓库保存的视图状态。
    ///   - staysInSource: 在发起窗口里显示，不改用已显示这个仓库的其它窗口。
    ///   - bookmarking: 是否记进书签：还没有书签的加入，已有的记下打开时间。
    /// - Returns: 显示这个仓库的窗口。
    @discardableResult
    func displayRepository(
        _ repository: RepositoryLocation,
        from source: RepositoryWindowController?,
        inNewWindow: Bool,
        showing view: RepositoryDestination? = nil,
        staysInSource: Bool = false,
        bookmarking: Bool = true
    ) -> RepositoryWindowController {
        let sourceIsOpen = source.map { source in windows.contains { $0 === source } } ?? false

        let destination: RepositoryWindowController =
            if staysInSource, sourceIsOpen, let source {
                source
            } else if
                !inNewWindow,
                let existing = windows.first(where: {
                    !$0.showsManager && $0.session.repository == repository
                })
            {
                existing
            } else if !inNewWindow, sourceIsOpen, let source {
                source
            } else {
                makeWindow()
            }

        if bookmarking {
            _ = try? bookmarks.recordOpened(repository)
        }

        recentDocuments.record(repository)
        let previous = destination.session.repository

        showSeparately(destination, when: inNewWindow) {
            if let view {
                destination.display(repository, showing: view)
            } else {
                destination.display(repository)
            }
        }

        if let previous, previous != repository { releaseConnection(previous) }
        NSApp.activate(ignoringOtherApps: true)

        return destination
    }

    /// 拖入或选择的文件夹只添加已验证的本机仓库，多个目录依次检查；只加了一个不是仓库的目录时询问是否在那里新建仓库。
    ///
    /// - Parameters:
    ///   - urls: 本机目录。
    ///   - source: 发起的窗口，询问与错误显示在这里。
    ///   - folder: 放进的书签文件夹；nil 表示最外层。
    ///   - index: 在文件夹里的位置；nil 表示放到最后。
    func addRepositories(
        _ urls: [URL],
        from source: RepositoryWindowController,
        into folder: Bookmark.ID? = nil,
        at index: Int? = nil
    ) {
        let request = UUID()

        addingTasks[request] = Task { [weak self, weak source] in
            guard let self else {
                return
            }

            defer { self.addingTasks[request] = nil }

            for (offset, url) in urls.enumerated() {
                do {
                    let repository = try await engine.hosts.verify(.local(path: url.path))
                    try Task.checkCancellation()

                    // 多个目录按拖入的顺序依次排在落点之后
                    try bookmarks.add(repository, into: folder, at: index.map { $0 + offset })
                    bookmarks.markAvailable(repository)
                } catch {
                    guard !Task.isCancelled, let source else {
                        return
                    }

                    if urls.count == 1, (error as? GitError)?.category == .notRepository {
                        source.presentNoRepositoryFound(url) { [weak self, weak source] in
                            guard let source else {
                                return
                            }

                            self?.createRepository(at: url.path, from: source, into: folder, at: index, opening: false)
                        }
                        return
                    }

                    source.showFailure(AppFailure(error: error, opening: true, location: .local(path: url.path)))
                    return
                }
            }
        }
    }

    /// 在本机新建仓库并加入书签；需要时在发起的窗口打开它。
    ///
    /// - Parameters:
    ///   - path: 新仓库的目录，不存在时连同上级目录一起建出。
    ///   - source: 发起的窗口，错误显示在这里。
    ///   - folder: 放进的书签文件夹；nil 表示最外层。
    ///   - index: 在文件夹里的位置；nil 表示放到最后。
    ///   - opening: 建好后是否在发起的窗口打开。
    func createRepository(
        at path: String,
        from source: RepositoryWindowController,
        into folder: Bookmark.ID?,
        at index: Int? = nil,
        opening: Bool
    ) {
        let request = UUID()

        addingTasks[request] = Task { [weak self, weak source] in
            guard let self else {
                return
            }

            defer { self.addingTasks[request] = nil }

            do {
                let created = try await engine.hosts.initialize(.local(path: path))
                let repository = try await engine.hosts.verify(created)
                try Task.checkCancellation()
                try bookmarks.add(repository, into: folder, at: index)

                if opening {
                    displayRepository(repository, from: source, inNewWindow: false)
                }
            } catch {
                guard !Task.isCancelled else {
                    return
                }

                source?.showFailure(AppFailure(error: error, opening: false, location: .local(path: path), writing: true))
            }
        }
    }

    /// 关闭或改选时废弃上一条打开请求。
    func cancelOpening(in source: RepositoryWindowController) {
        if let request = source.openingRequest {
            openingTasks[request]?.cancel()
            openingTasks[request] = nil
        }

        source.openingRequest = nil
        source.session.isOpening = false
    }

    /// 丢失页的自动重试：不询问用户地重新验证位置，仓库回来了就在这个窗口换回仓库界面。
    ///
    /// 仍打不开时保持丢失页，不报错，也不改书签的失效标记；服务器仓库收回这次建立的连接。
    /// 窗口里还有打开或重试没结束时不发起；重试占用窗口的打开请求，关窗或开始别的打开时一起取消。
    /// 验证完时窗口已经离开这一页的，同样不换回仓库。
    ///
    /// - Parameters:
    ///   - location: 丢失页所指的仓库。
    ///   - source: 显示丢失页的窗口。
    ///   - verify: 验证位置的方式，返回规范化后的仓库位置。
    /// - Returns: 重试的任务；没有发起时为 nil。
    @discardableResult
    func retryMissingRepository(
        _ location: RepositoryLocation,
        in source: RepositoryWindowController,
        verify: (@MainActor (RepositoryLocation, Bool) async throws -> RepositoryLocation)? = nil
    ) -> Task<Void, Never>? {
        guard source.openingRequest == nil else {
            return nil
        }

        let request = UUID()
        source.openingRequest = request

        let task = Task { [weak self, weak source] in
            guard let self else {
                return
            }

            defer {
                self.openingTasks[request] = nil

                if source?.openingRequest == request {
                    source?.openingRequest = nil
                }
            }

            do {
                // 重试不是用户发起的：服务器仓库只用已存的凭据，取不到按打不开处理
                let repository: RepositoryLocation =
                    if let verify {
                        try await verify(location, false)
                    } else {
                        try await engine.hosts.verify(location, allowsInteraction: false)
                    }
                let addsBookmark = await addsBookmark(opening: location, verifiedAs: repository, allowsInteraction: false)
                try Task.checkCancellation()

                showRetriedRepository(repository, replacing: location, in: source, bookmarking: addsBookmark)
            } catch {
                guard !Task.isCancelled else {
                    return
                }

                releaseConnection(location)
            }
        }

        openingTasks[request] = task
        return task
    }
}

// MARK: - Private

extension SpookyApplicationController {
    /// 打开成功的仓库还没有书签时是否自动加入：General 页关着列出工作树时，主工作树之外的工作树不加入。
    ///
    /// 已有书签或列出工作树时不用读取；工作树读不出时照常加入。
    ///
    /// - Parameters:
    ///   - location: 要打开的位置，连接已经建立。
    ///   - repository: Git 确认后的仓库位置。
    private func addsBookmark(
        opening location: RepositoryLocation,
        verifiedAs repository: RepositoryLocation,
        allowsInteraction: Bool = true
    ) async -> Bool {
        let showsWorktrees = RepositoryManagerPreferences.showsWorktrees(in: bookmarks.persistence)

        // 快速路径：已有书签或列表已展开工作树时直接加入，无需列工作树
        if showsWorktrees || bookmarks.bookmark(for: location) != nil || bookmarks.bookmark(for: repository) != nil {
            return true
        }

        let worktrees = try? await engine.hosts.listWorktrees(at: location, allowsInteraction: allowsInteraction)

        return bookmarks.core.shouldAddOnOpen(
            opening: location,
            verified: repository,
            showsWorktrees: showsWorktrees,
            worktrees: worktrees
        )
    }

    /// 丢失页的重试验证通过后，在这个窗口换回仓库界面。
    ///
    /// 重试期间窗口关掉或离开了丢失页（如回到仓库管理）时不换回，收回这次建立的连接。
    ///
    /// - Parameters:
    ///   - repository: Git 确认后的仓库位置。
    ///   - location: 丢失页所指的仓库。
    ///   - source: 显示丢失页的窗口。
    ///   - bookmarking: 是否记进书签。
    private func showRetriedRepository(
        _ repository: RepositoryLocation,
        replacing location: RepositoryLocation,
        in source: RepositoryWindowController?,
        bookmarking: Bool
    ) {
        guard let source, source.missingLocation == location else {
            releaseConnection(location)
            return
        }

        _ = try? bookmarks.relocate(location, to: repository)

        displayRepository(
            repository,
            from: source,
            inNewWindow: false,
            staysInSource: true,
            bookmarking: bookmarking
        )
    }

    /// 打开失败：路径不存在或服务器连不上时整页显示丢失页，其余失败显示错误 sheet。
    ///
    /// 丢失页与打开成功时一样落在发起的窗口；显式新窗口打开时落在新窗口。
    private func showOpeningFailure(
        _ error: any Error,
        at location: RepositoryLocation,
        from source: RepositoryWindowController?,
        inNewWindow: Bool
    ) {
        let reason = MissingRepositoryView.reason(for: location, error: error)
        let reusable = reason != nil && inNewWindow ? nil : source
        let destination = reusable.flatMap { reusable in windows.first { $0 === reusable } } ?? makeWindow()
        destination.showWindow(nil)

        guard let reason else {
            destination.showFailure(AppFailure(error: error, opening: true, location: location))
            return
        }

        destination.showMissingRepository(location, reason: reason)
    }

    /// 创建控制器并纳入应用生命周期。
    ///
    /// - Parameter session: 可选的仓库会话；测试据此注入隔离读取边界。
    func makeWindow(session: RepositorySession? = nil) -> RepositoryWindowController {
        let controller = RepositoryWindowController(coordinator: self, session: session)
        windows.append(controller)
        return controller
    }
}
