import AppKit
import SpookyMacAdapters

// MARK: - Menu

extension SpookyApplicationController {
    /// 主菜单只提供已有功能及必要的系统窗口、文本动作。
    func configureMenu() {
        let menu = NSMenu()
        NSApp.mainMenu = menu

        configureApplicationMenu(in: menu)
        configureFileMenu(in: menu)
        configureEditMenu(in: menu)
        configureViewMenu(in: menu)
        configureRepositoryMenu(in: menu)
        configureWorkingCopyMenu(in: menu)
        configureWindowMenu(in: menu)
        configureDeveloperMenu(in: menu)
        configureHelpMenu(in: menu)
    }

    /// 应用菜单：关于、检查更新、设置、系统的 Services、隐藏与退出。
    private func configureApplicationMenu(in menu: NSMenu) {
        let application = addMenu("app.name", to: menu)
        addItem("menu.about", action: #selector(showAbout), target: self, to: application)

        // 检查与下载进行中时由更新器禁用这一项
        addItem(
            "updates.check",
            action: #selector(UpdateController.checkForUpdates(_:)),
            target: UpdateController.shared,
            to: application
        )

        application.addItem(.separator())
        addItem("settings.title", action: #selector(showSettings), key: ",", target: self, to: application)

        // Services 的内容由系统按当前选中的内容填充
        application.addItem(.separator())
        NSApp.servicesMenu = addMenu("menu.services", to: application)

        application.addItem(.separator())
        addItem("menu.hide", action: #selector(NSApplication.hide(_:)), key: "h", to: application)
        addItem(
            "menu.hideOthers",
            action: #selector(NSApplication.hideOtherApplications(_:)),
            key: "h",
            modifiers: [.command, .option],
            to: application
        )
        addItem("menu.showAll", action: #selector(NSApplication.unhideAllApplications(_:)), to: application)

        application.addItem(.separator())
        addItem("menu.quit", action: #selector(NSApplication.terminate(_:)), key: "q", to: application)
    }

    /// File 菜单：新窗口与新标签、打开本机或服务器仓库、最近仓库、快捷操作、克隆，以及关闭与仓库位置的动作。
    private func configureFileMenu(in menu: NSMenu) {
        let file = addMenu("menu.file", to: menu)
        addItem("menu.newWindow", action: #selector(newWindow), key: "n", target: self, to: file)

        // 由前台的仓库窗口加到它的标签组；没有仓库窗口在前台时开新窗口
        addItem("menu.newTab", action: #selector(NSResponder.newWindowForTab(_:)), key: "t", to: file)
        addItem("action.openLocal", action: #selector(openRepositoryPanel), key: "o", target: self, to: file)

        addItem("action.addRemote", action: #selector(addRemoteRepository), target: self, to: file)
        let recentMenu = addMenu("menu.openRecent", to: file)
        recentMenu.delegate = self
        addItem(
            "quickActions.menu",
            action: #selector(RepositoryWindowController.showQuickActions),
            key: "a",
            modifiers: [.command, .shift],
            to: file
        )

        file.addItem(.separator())
        addItem(
            "clone.menu",
            action: #selector(cloneRepository),
            key: "c",
            modifiers: [.control, .command],
            target: self,
            to: file
        )

        file.addItem(.separator())
        addItem("action.closeRepository", action: #selector(RepositoryWindowController.closeRepository), to: file)
        addItem("menu.closeWindow", action: #selector(NSWindow.performClose(_:)), key: "w", to: file)

        file.addItem(.separator())
        addItem("action.revealFinder", action: #selector(RepositoryWindowController.revealInFinder), to: file)
        addItem("action.openTerminal", action: #selector(RepositoryWindowController.openInTerminal), to: file)
    }

    /// View 菜单：仓库管理、工作区、历史、储藏与 Reflog 视图，后退与前进，工作区文件列表、历史与 Diff 的显示选项，刷新，窗口版式、侧边栏、标题与工具栏，以及全屏。
    private func configureViewMenu(in menu: NSMenu) {
        let view = addMenu("menu.view", to: menu)

        addItem(
            "menu.showRepositories",
            action: #selector(showRepositoryManager),
            key: "r",
            modifiers: [.control, .command],
            target: self,
            to: view
        )

        view.addItem(.separator())
        addItem("menu.showWorkingCopy", action: #selector(RepositoryWindowController.showWorkingCopy), key: "1", to: view)
        addItem("menu.showHistory", action: #selector(RepositoryWindowController.showHistory), key: "2", to: view)
        addItem("stash.show", action: #selector(RepositoryWindowController.showStashes), key: "3", to: view)
        addItem("pr.show.menu", action: #selector(RepositoryWindowController.showPullRequests), key: "4", to: view)
        addItem(
            "review.show",
            action: #selector(RepositoryWindowController.showBranchesReview),
            key: "5",
            to: view
        )
        addItem("reflog.show", action: #selector(RepositoryWindowController.showReflog), key: "6", to: view)
        addItem(
            "history.showHead",
            action: #selector(RepositoryWindowController.showHeadBranch),
            key: "0",
            to: view
        )

        view.addItem(.separator())
        addItem("navigation.back", action: #selector(RepositoryWindowController.navigateBack), key: "[", to: view)
        addItem(
            "navigation.forward",
            action: #selector(RepositoryWindowController.navigateForward),
            key: "]",
            to: view
        )

        view.addItem(.separator())
        configureWorkingCopyStatusMenu(in: view)
        configureHistoryMenu(in: view)
        configureSidebarMenu(in: view)

        view.addItem(.separator())
        configureHistoryDiffsMenu(in: view)
        configureDiffViewMenu(in: view)
        configureDiffContextMenu(in: view)

        view.addItem(.separator())
        addItem("action.refresh", action: #selector(RepositoryWindowController.refreshRepository), key: "r", to: view)

        // 窗口版式、侧边栏、标题与工具栏：版式与标题的偏好所有仓库窗口共用，工具栏的显示与排布由工具栏自动保存
        view.addItem(.separator())
        configureWindowLayoutMenu(in: view)
        addItem(
            "menu.hideSidebar",
            action: #selector(RepositoryWindowController.toggleSidebarVisibility),
            key: "s",
            modifiers: [.control, .command],
            to: view
        )
        addItem("menu.hideWindowTitle", action: #selector(RepositoryWindowController.toggleWindowTitle), to: view)
        addItem("menu.showToolbar", action: #selector(NSWindow.toggleToolbarShown(_:)), to: view)
        addItem("menu.customizeToolbar", action: #selector(NSWindow.runToolbarCustomizationPalette(_:)), to: view)

        view.addItem(.separator())
        addItem(
            "menu.fullscreen",
            action: #selector(NSWindow.toggleFullScreen(_:)),
            key: "f",
            modifiers: [.control, .command],
            to: view
        )
    }

    /// 工作区状态子菜单：平铺与树形、显示未改动、被忽略与 assume-unchanged 的文件。
    private func configureWorkingCopyStatusMenu(in view: NSMenu) {
        let status = addMenu("files.statusMenu", to: view)
        addItem(
            "working.tree",
            action: #selector(RepositoryWindowController.viewAsTree),
            key: "t",
            modifiers: [.control, .command],
            to: status
        )
        addItem(
            "working.list",
            action: #selector(RepositoryWindowController.viewAsList),
            key: "l",
            modifiers: [.control, .command],
            to: status
        )

        status.addItem(.separator())
        addItem(
            "files.showNonModified",
            action: #selector(RepositoryWindowController.toggleNonModifiedItems),
            key: "m",
            modifiers: [.control, .command],
            to: status
        )
        addItem(
            "files.showIgnored",
            action: #selector(RepositoryWindowController.toggleIgnoredItems),
            key: "i",
            modifiers: [.control, .command],
            to: status
        )
        addItem(
            "files.showAssumeUnchanged",
            action: #selector(RepositoryWindowController.toggleAssumeUnchangedItems),
            to: status
        )
    }

    /// 历史子菜单：与列表头设置按钮相同的提交图、第一父、排序、分组、行高与签名校验。
    private func configureHistoryMenu(in view: NSMenu) {
        let history = addMenu("history.title", to: view)
        HistoryViewMenu.addItems(to: history, keyEquivalents: true)
    }

    /// 变更集子菜单：全部展开、全部收起，以及一行标题下的自动展开阈值。
    private func configureHistoryDiffsMenu(in view: NSMenu) {
        let changes = addMenu("history.diffs", to: view)
        addItem(
            "history.expandAll",
            action: #selector(RepositoryWindowController.expandChanges),
            key: "\u{f703}",
            modifiers: [.control, .command],
            to: changes
        )
        addItem(
            "history.collapseAll",
            action: #selector(RepositoryWindowController.collapseChanges),
            key: "\u{f702}",
            modifiers: [.control, .command],
            to: changes
        )

        changes.addItem(.separator())

        // 阈值上方的标题行没有动作，菜单自动把它置为不可用
        changes.addItem(
            NSMenuItem(title: AppLocalization.text("history.autoExpand.title"), action: nil, keyEquivalent: "")
        )

        for threshold in [0, 5, 10, 15, 20, 25, 50, Int.max] {
            let title =
                threshold == 0
                    ? AppLocalization.text("history.autoExpand.never")
                    : (
                        threshold == Int.max
                            ? AppLocalization.text("history.autoExpand.always")
                            : AppLocalization.text("history.autoExpand.items", threshold)
                    )

            let item = NSMenuItem(
                title: title,
                action: #selector(setAutoExpand(_:)),
                keyEquivalent: ""
            )
            item.tag = threshold
            item.target = self
            changes.addItem(item)
        }
    }

    /// Diff 视图子菜单：单栏与两栏各一项，当前的视图打勾。
    private func configureDiffViewMenu(in view: NSMenu) {
        let diffView = addMenu("diff.viewMenu", to: view)

        // 各项共用一个动作，带着选中后要换成的视图
        for mode in DiffViewMode.allCases {
            let item = NSMenuItem(
                title: mode.title,
                action: #selector(RepositoryWindowController.setDiffViewMode(_:)),
                keyEquivalent: ""
            )

            item.representedObject = mode
            diffView.addItem(item)
        }
    }

    /// Diff 上下文行数子菜单：每个档位一项，当前值打勾。
    private func configureDiffContextMenu(in view: NSMenu) {
        let context = addMenu("diff.contextMenu", to: view)

        for lines in DiffOptions.contextChoices {
            let item = NSMenuItem(
                title: DiffPreferences.contextTitle(lines),
                action: #selector(RepositoryWindowController.setDiffContextLines(_:)),
                keyEquivalent: ""
            )
            item.tag = lines
            context.addItem(item)
        }
    }

    /// 窗口版式子菜单：按窗口宽度自动取，或固定用极窄版式、常规版式；当前的选择打勾。
    private func configureWindowLayoutMenu(in view: NSMenu) {
        let layout = addMenu("menu.layout", to: view)

        let modes: [(mode: RepositoryWindowLayoutMode, key: String)] = [
            (.automatic, "menu.layout.automatic"),
            (.narrow, "menu.layout.narrow"),
            (.regular, "menu.layout.wide"),
        ]

        // 三项共用一个动作，标签是取版式方式的原始值
        for entry in modes {
            addItem(entry.key, action: #selector(RepositoryWindowController.setLayoutMode(_:)), to: layout)
            layout.items.last?.tag = entry.mode.rawValue
        }
    }

    /// Repository 菜单：获取、拉取、同步与推送，发布分支、标签与仓库，获取与更新子模块，添加远端、子模块与工作树，新建分支、标签与请求，导出与比较版本，LFS，以及打开比较工具。
    private func configureRepositoryMenu(in menu: NSMenu) {
        let repository = addMenu("menu.repository", to: menu)
        configureSyncItems(in: repository)

        addItem("sync.publishMenu", action: #selector(RepositoryWindowController.publishBranch), to: repository)
        addItem("tag.publishMainMenu", action: #selector(RepositoryWindowController.publishTag), to: repository)
        addItem("publish.menu", action: #selector(RepositoryWindowController.publishRepository), to: repository)

        repository.addItem(.separator())
        addItem("menu.fetchSubmodule", action: #selector(RepositoryWindowController.fetchSubmodule), to: repository)
        addItem("menu.fetchAllSubmodules", action: #selector(RepositoryWindowController.fetchAllSubmodules), to: repository)
        addItem("menu.updateSubmodule", action: #selector(RepositoryWindowController.updateSubmodule), to: repository)
        addItem("menu.updateAllSubmodules", action: #selector(RepositoryWindowController.updateAllSubmodules), to: repository)

        repository.addItem(.separator())
        addItem("remote.addMainMenu", action: #selector(RepositoryWindowController.addRemote), to: repository)
        addItem("menu.addSubmodule", action: #selector(RepositoryWindowController.addSubmodule), to: repository)
        addItem("menu.addWorktree", action: #selector(RepositoryWindowController.addWorktree), to: repository)

        repository.addItem(.separator())
        addItem(
            "branch.createMenu",
            action: #selector(RepositoryWindowController.createBranch),
            key: "b",
            to: repository
        )
        addItem(
            "tag.createMenu",
            action: #selector(RepositoryWindowController.createTag),
            key: "t",
            modifiers: [.shift, .command],
            to: repository
        )

        repository.addItem(.separator())
        addItem(
            "pr.create.menu",
            action: #selector(RepositoryWindowController.createPullRequest),
            key: "p",
            modifiers: [.control, .command],
            to: repository
        )

        repository.addItem(.separator())
        addItem("export.menu", action: #selector(RepositoryWindowController.exportRevision), to: repository)
        addItem("compare.menu", action: #selector(RepositoryWindowController.compareRevisions), to: repository)

        repository.addItem(.separator())
        configureLFSMenu(in: repository)

        repository.addItem(.separator())
        addItem(
            "externalTool.openDiffTool",
            action: #selector(RepositoryWindowController.openDiffTool),
            key: "d",
            modifiers: [.shift, .command],
            to: repository
        )
    }

    /// LFS 子菜单：更新钩子，LFS 对象的获取、拉取与推送，以及新建跟踪规则；每次打开时读一次仓库是否启用了 Git LFS。
    private func configureLFSMenu(in repository: NSMenu) {
        let lfs = addMenu("lfs.menu", to: repository)
        lfs.delegate = LFSMenuReader.shared

        addItem("lfs.menu.update", action: #selector(RepositoryWindowController.updateLFS), to: lfs)

        lfs.addItem(.separator())
        addItem("lfs.menu.fetch", action: #selector(RepositoryWindowController.fetchLFS), to: lfs)
        addItem("lfs.menu.pull", action: #selector(RepositoryWindowController.pullLFS), to: lfs)
        addItem("lfs.menu.push", action: #selector(RepositoryWindowController.pushLFS), to: lfs)

        lfs.addItem(.separator())
        addItem("lfs.menu.track", action: #selector(RepositoryWindowController.trackLFS), to: lfs)
    }

    /// 获取、拉取与同步一组，推送 HEAD、安全强推与推送任意版本另起一组；获取、拉取、同步与推送按住 ⌥ 换成快速操作。
    private func configureSyncItems(in repository: NSMenu) {
        addItem(
            "sync.fetchMenu",
            action: #selector(RepositoryWindowController.fetch),
            key: "f",
            modifiers: [.shift, .command],
            to: repository
        )
        addAlternate(
            "sync.quickFetch",
            action: #selector(RepositoryWindowController.quickFetch),
            key: "f",
            to: repository
        )
        addItem("sync.fetchAll", action: #selector(RepositoryWindowController.fetchAll), to: repository)
        addItem(
            "sync.pullMenu",
            action: #selector(RepositoryWindowController.pull),
            key: "p",
            modifiers: [.shift, .command],
            to: repository
        )
        addAlternate(
            "sync.quickPull",
            action: #selector(RepositoryWindowController.quickPull),
            key: "p",
            to: repository
        )
        addItem(
            "sync.syncMenu",
            action: #selector(RepositoryWindowController.sync),
            key: "y",
            modifiers: [.shift, .command],
            to: repository
        )
        addAlternate(
            "sync.quickSync",
            action: #selector(RepositoryWindowController.quickSync),
            key: "y",
            to: repository
        )
        repository.addItem(.separator())
        addItem(
            "sync.pushMenu",
            action: #selector(RepositoryWindowController.push),
            key: "u",
            modifiers: [.shift, .command],
            to: repository
        )
        addAlternate(
            "sync.quickPushMenu",
            action: #selector(RepositoryWindowController.quickPush),
            key: "u",
            to: repository
        )
        addItem(
            "sync.forcePushMenu",
            action: #selector(RepositoryWindowController.forcePushWithLease),
            key: "u",
            modifiers: [.control, .command],
            to: repository
        )
        addItem(
            "sync.pushToMenu",
            action: #selector(RepositoryWindowController.pushRevision),
            to: repository
        )
    }

    /// Working Copy 菜单：检出版本，合并、变基与应用补丁，储藏，丢弃全部改动与重置 HEAD，提交与暂存，丢弃所选改动，
    /// 以及用比较工具比较；组与组之间一条分隔线。
    private func configureWorkingCopyMenu(in menu: NSMenu) {
        let working = addMenu("workspace.title", to: menu)
        addItem(
            "rewrite.checkout.menu",
            action: #selector(RepositoryWindowController.checkoutRevision),
            key: "b",
            modifiers: [.shift, .command],
            to: working
        )

        working.addItem(.separator())
        configureMergeItems(in: working)

        working.addItem(.separator())
        configureStashItems(in: working)

        working.addItem(.separator())
        addItem("working.discardAllMenu", action: #selector(RepositoryWindowController.discardAll), to: working)
        addItem("rewrite.reset.menu", action: #selector(RepositoryWindowController.resetHead), to: working)

        working.addItem(.separator())
        configureCommitItems(in: working)

        working.addItem(.separator())
        addItem(
            "working.discardMenu",
            action: #selector(RepositoryWindowController.discardSelected),
            key: "\u{8}",
            modifiers: [.shift, .command],
            to: working
        )

        configureCompareMenu(in: working)
    }

    /// 合并与变基（按住 ⌥ 换成快速操作）、变基到别处与应用补丁。
    private func configureMergeItems(in working: NSMenu) {
        addItem(
            "sync.mergeMenu",
            action: #selector(RepositoryWindowController.merge),
            key: "m",
            modifiers: [.shift, .command],
            to: working
        )
        addAlternate(
            "sync.quickMerge",
            action: #selector(RepositoryWindowController.quickMerge),
            key: "m",
            to: working
        )
        addItem(
            "sync.rebaseMenu",
            action: #selector(RepositoryWindowController.rebase),
            key: "r",
            modifiers: [.shift, .command],
            to: working
        )
        addAlternate(
            "sync.quickRebase",
            action: #selector(RepositoryWindowController.quickRebase),
            key: "r",
            to: working
        )
        addItem(
            "rewrite.rebaseOnto.menu",
            action: #selector(RepositoryWindowController.rebaseOnto),
            key: "r",
            modifiers: [.control, .shift, .command],
            to: working
        )
        addItem("files.applyPatch.menu", action: #selector(RepositoryWindowController.applyPatch), to: working)
    }

    /// 保存储藏、应用储藏与创建快照。
    private func configureStashItems(in working: NSMenu) {
        addItem(
            "stash.saveMenu",
            action: #selector(RepositoryWindowController.saveStash),
            key: "s",
            modifiers: [.shift, .command],
            to: working
        )
        addItem(
            "stash.applyMenu",
            action: #selector(RepositoryWindowController.applyStash),
            key: "s",
            modifiers: [.option, .shift, .command],
            to: working
        )
        addItem(
            "stash.snapshotMenu",
            action: #selector(RepositoryWindowController.createSnapshot),
            key: "s",
            modifiers: [.control, .shift, .command],
            to: working
        )
    }

    /// 提交，暂存与取消暂存所选文件，以及暂存与取消暂存全部本地改动。
    private func configureCommitItems(in working: NSMenu) {
        addItem(
            "working.commitMenu",
            action: #selector(RepositoryWindowController.composeCommit),
            key: "c",
            modifiers: [.shift, .command],
            to: working
        )
        addItem("working.stage", action: #selector(RepositoryWindowController.stageSelected), to: working)
        addItem("working.unstage", action: #selector(RepositoryWindowController.unstageSelected), to: working)
        addItem(
            "working.stageAllMenu",
            action: #selector(RepositoryWindowController.stageAll),
            key: "e",
            modifiers: [.shift, .command],
            to: working
        )
        addItem(
            "working.unstageAllMenu",
            action: #selector(RepositoryWindowController.unstageAll),
            key: "e",
            modifiers: [.option, .shift, .command],
            to: working
        )
    }

    /// Working Copy 菜单末尾的 Compare 子菜单：用比较工具比较所选文件的工作区、暂存区与 HEAD 版本。
    private func configureCompareMenu(in working: NSMenu) {
        working.addItem(.separator())

        let compare = addMenu("externalTool.compare", to: working)
        addItem(
            "externalTool.compare.workingTreeToBase",
            action: #selector(RepositoryWindowController.compareWorkingTreeToBase),
            key: "d",
            modifiers: [.control, .shift, .command],
            to: compare
        )
        addItem(
            "externalTool.compare.workingTreeToIndex",
            action: #selector(RepositoryWindowController.compareWorkingTreeToIndex),
            to: compare
        )
        addItem(
            "externalTool.compare.indexToBase",
            action: #selector(RepositoryWindowController.compareIndexToBase),
            to: compare
        )
    }

    /// Window 菜单：最小化与缩放、Activity、前置全部窗口，三组之间各一条分隔线；并登记为应用的窗口菜单。
    private func configureWindowMenu(in menu: NSMenu) {
        let window = addMenu("menu.window", to: menu)
        NSApp.windowsMenu = window

        addItem("menu.minimize", action: #selector(NSWindow.performMiniaturize(_:)), key: "m", to: window)
        addItem("menu.zoom", action: #selector(NSWindow.performZoom(_:)), to: window)

        window.addItem(.separator())
        addItem(
            "activity.title",
            action: #selector(showActivity),
            key: "0",
            modifiers: [.control, .command],
            target: self,
            to: window
        )

        window.addItem(.separator())
        addItem("menu.bringAll", action: #selector(NSApplication.arrangeInFront(_:)), to: window)
    }

    /// 创建带本地化标题的子菜单。
    func addMenu(_ key: String, to parent: NSMenu) -> NSMenu {
        let item = NSMenuItem(title: AppLocalization.text(key), action: nil, keyEquivalent: "")
        let submenu = NSMenu(title: item.title)
        item.submenu = submenu
        parent.addItem(item)
        return submenu
    }

    /// 按住 ⌥ 时替换上一项的快速操作：同一个按键，修饰键是 ⌥⇧⌘。
    private func addAlternate(_ key: String, action: Selector, key shortcut: String, to menu: NSMenu) {
        addItem(key, action: action, key: shortcut, modifiers: [.option, .shift, .command], to: menu)
        menu.items.last?.isAlternate = true
    }

    /// 统一菜单文案、快捷键和响应链目标。
    func addItem(
        _ key: String,
        action: Selector,
        key shortcut: String = "",
        modifiers: NSEvent.ModifierFlags = .command,
        target: AnyObject? = nil,
        to menu: NSMenu
    ) {
        let item = NSMenuItem(title: AppLocalization.text(key), action: action, keyEquivalent: shortcut)
        item.keyEquivalentModifierMask = modifiers
        item.target = target
        menu.addItem(item)
    }
}
