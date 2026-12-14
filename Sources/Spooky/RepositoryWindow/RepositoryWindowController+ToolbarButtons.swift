import AppKit
import SpookyMacAdapters

// MARK: - RepositoryToolbar + Custom Buttons

extension RepositoryToolbar {
    /// 自定义按钮的标签最宽 120 pt，超出时截短。
    static let customButtonLabelWidth: CGFloat = 120

    /// 自定义按钮项标识的前缀，后接按钮的标识。
    private static let customButtonPrefix = "customButton."

    /// 自定义按钮在工具栏里的项标识。
    ///
    /// - Parameter button: 自定义按钮。
    static func identifier(of button: CustomToolbarButton) -> NSToolbarItem.Identifier {
        NSToolbarItem.Identifier(customButtonPrefix + button.id.uuidString)
    }

    /// 项标识对应的自定义按钮的标识。
    ///
    /// - Parameter identifier: 工具栏项的标识。
    /// - Returns: 按钮的标识；不是自定义按钮的项为 nil。
    static func customButtonID(of identifier: NSToolbarItem.Identifier) -> UUID? {
        guard identifier.rawValue.hasPrefix(customButtonPrefix) else {
            return nil
        }

        return UUID(uuidString: String(identifier.rawValue.dropFirst(customButtonPrefix.count)))
    }

    /// 自定义按钮在工具栏上的标签：按工具栏标签的 11 pt 系统字体量，名称宽过 ``customButtonLabelWidth`` 时，
    /// 截成放得下的最长前缀，末尾加省略号。
    ///
    /// 工具栏不截断标签，标签多宽按钮就多宽。
    ///
    /// - Parameter name: 按钮的名称。
    static func customButtonLabel(_ name: String) -> String {
        let font = NSFont.systemFont(ofSize: NSFont.smallSystemFontSize)
        let width = { (text: String) in
            NSAttributedString(string: text, attributes: [.font: font]).size().width
        }

        guard width(name) > customButtonLabelWidth else {
            return name
        }

        // 按字符二分，找加上省略号后仍放得下的最长前缀
        let characters = Array(name)
        var low = 0
        var high = characters.count

        while low < high {
            let middle = (low + high + 1) / 2

            if width(String(characters[..<middle]) + "…") <= customButtonLabelWidth {
                low = middle
            } else {
                high = middle - 1
            }
        }

        let prefix = String(characters[..<low])

        // 截在空白处时不在省略号前留下空格
        return String(prefix.reversed().drop { $0.isWhitespace }.reversed()) + "…"
    }
}

// MARK: - Custom Buttons

extension RepositoryWindowController {
    /// 自定义面板里列出的自定义按钮，按添加的先后，排在内置项之后。
    var customButtonIdentifiers: [NSToolbarItem.Identifier] {
        toolbarButtons.buttons.map(RepositoryToolbar.identifier(of:))
    }

    /// 按项标识创建自定义按钮。
    ///
    /// - Parameter identifier: 工具栏项的标识。
    /// - Returns: 工具栏项；标识不是自定义按钮，或按钮已删除时为 nil，以前保存的排布里留着的已删除按钮由系统跳过。
    func makeCustomButtonItem(_ identifier: NSToolbarItem.Identifier) -> NSToolbarItem? {
        guard
            let id = RepositoryToolbar.customButtonID(of: identifier),
            let button = toolbarButtons.button(id)
        else { return nil }

        let item = RepositoryToolbar.actionItem(identifier)
        item.target = self
        item.action = #selector(runCustomButton(_:))
        configure(item, with: button)

        return item
    }

    /// 自定义按钮：在本机运行它的脚本；没能运行或没有正常结束时，在本窗口弹出错误框。
    /// 脚本运行期间经 `spooky` 命令发来的通知、对话框与视图切换请求随到随处理。
    ///
    /// - Parameter sender: 工具栏里的按钮，或按钮在溢出菜单里的一项。
    @objc
    func runCustomButton(_ sender: Any?) {
        let toolbarID = (sender as? NSToolbarItem)
            .flatMap { RepositoryToolbar.customButtonID(of: $0.itemIdentifier) }

        let id = toolbarID ?? (sender as? NSMenuItem)?.representedObject as? UUID

        guard
            let id,
            let button = toolbarButtons.button(id),
            let location = session.repository
        else { return }

        let branch = session.status?.branch

        // 服务器断开时读不到远端配置，不等连接，不设远端的变量
        let readsRemotes = location.host == nil || session.connectionState == .connected
        let session = session
        let transport = session.engine.transport
        let sidebarDefaults = sidebarDefaults
        let initialSidebarVisible = hasRepositoryContent ? isSidebarShown : nil

        Task { [weak self] in
            var remotes: [RemoteConfiguration] = []

            if readsRemotes, session.isConnected {
                remotes = (try? await session.remoteConfigurations()) ?? []
            }

            // 启动前优先读取当前窗口最新的侧边栏可见状态，窗口已关时回退到点按时的快照
            let sidebarVisible = self.map { $0.hasRepositoryContent ? $0.isSidebarShown : nil }
                ?? initialSidebarVisible

            let variables = CustomToolbarScript.variables(
                location: location,
                branch: branch,
                remotes: remotes,
                diffView: .current(),
                sidebarMode: .current(in: sidebarDefaults),
                sidebarVisible: sidebarVisible
            )

            do {
                try await CustomToolbarScript.run(
                    button.script,
                    variables: variables,
                    location: location,
                    settings: transport.localSettings
                ) { [weak self] request in
                    Self.respond(to: request, in: self)
                }
            } catch {
                self?.showFailure(AppFailure(error: error, opening: false, location: location))
            }
        }
    }

    /// 按钮增删改后更新工具栏：已删除的按钮从工具栏移除，其余的重写标签、图标与提示；每次变化后接着观察。
    func observeToolbarButtons() {
        withObservationTracking {
            _ = toolbarButtons.buttons
        } onChange: { [weak self] in
            Task { @MainActor [weak self] in
                guard let self else {
                    return
                }

                updateCustomButtonItems()
                observeToolbarButtons()
            }
        }
    }
}

// MARK: - Private

extension RepositoryWindowController {
    /// 脚本经 `spooky` 命令发来的请求：通知由 Spooky 发出，Diff 视图与侧边栏模式写入全局偏好，窗口已经关掉也照常生效；
    /// 对话框与侧边栏显隐作用于点按按钮的窗口。
    ///
    /// - Parameters:
    ///   - request: 脚本发来的请求。
    ///   - controller: 点按按钮的窗口；已经关掉时为 nil。
    private static func respond(
        to request: CustomToolbarScript.Request,
        in controller: RepositoryWindowController?
    ) {
        switch request {
        case .notify(let title, let body):
            SystemNotifications.shared.post(title: title, body: body)

        case .dialog(let title, let message, let content):
            controller?.showScriptDialog(title: title, message: message, content: content)

        case .diffView(let action):
            let mode: DiffViewMode =
                switch action {
                case .unified:
                    .unified

                case .sideBySide:
                    .sideBySide

                case .toggle:
                    DiffViewMode.current() == .unified ? .sideBySide : .unified
                }

            UserDefaults.standard.set(mode.rawValue, forKey: DiffViewMode.preferenceKey)

        case .sidebar(let action):
            respondToSidebar(action, in: controller)
        }
    }

    /// 处理 `spooky sidebar` 请求：模式切换写入全局偏好并立即同步点按按钮的窗口，显隐作用于点按按钮的窗口。
    ///
    /// - Parameters:
    ///   - action: 侧边栏动作。
    ///   - controller: 点按按钮的窗口；已经关掉时为 nil。
    private static func respondToSidebar(
        _ action: CustomToolbarScript.Request.SidebarAction,
        in controller: RepositoryWindowController?
    ) {
        let defaults = controller?.sidebarDefaults ?? .standard

        switch action {
        case .fixed:
            defaults.set(SidebarPresentation.fixed.rawValue, forKey: SidebarPresentation.key)
            controller?.applySidebarPresentation()

        case .floating:
            defaults.set(SidebarPresentation.floating.rawValue, forKey: SidebarPresentation.key)
            controller?.applySidebarPresentation()

        case .toggle:
            let next: SidebarPresentation = SidebarPresentation.current(in: defaults) == .fixed
                ? .floating
                : .fixed

            defaults.set(next.rawValue, forKey: SidebarPresentation.key)
            controller?.applySidebarPresentation()

        case .show:
            controller?.setSidebarShown(true)

        case .hide:
            controller?.setSidebarShown(false)

        case .toggleVisibility:
            controller?.toggleSidebarVisibility()
        }
    }

    /// 按按钮写入工具栏项：截短的名称作标签、面板里的名字与溢出菜单里的标题，提示写完整的名称，系统符号作图标。
    ///
    /// 这台 Mac 上没有的符号换成新按钮的默认图标。
    private func configure(_ item: NSToolbarItem, with button: CustomToolbarButton) {
        item.label = RepositoryToolbar.customButtonLabel(button.name)
        item.paletteLabel = item.label
        item.toolTip = button.name

        let image = AppSymbol.image(button.symbol, side: 18, accessibilityDescription: button.name)
            ?? AppSymbol.image(CustomToolbarButton.defaultSymbol, side: 18, accessibilityDescription: button.name)

        item.image = RepositoryToolbar.image(image)

        // 溢出菜单里的一项以按钮的标识认出是哪个按钮
        let menuItem = NSMenuItem(
            title: item.label,
            action: #selector(runCustomButton(_:)),
            keyEquivalent: ""
        )

        menuItem.target = self
        menuItem.representedObject = button.id
        menuItem.image = image
        item.menuFormRepresentation = menuItem
    }

    /// 脚本要的对话框：复用 Git 错误框，头部是应用图标；窗口已有 sheet 时叠在它上面。
    ///
    /// 有内容时可以拉大，与 Git 错误框共用记住的尺寸；没有内容时只有头部与 Close。
    private func showScriptDialog(title: String, message: String, content: String) {
        guard let window else {
            return
        }

        let autosaveName = content.isEmpty ? nil : "GitErrorDialog"

        DialogWindow.present(on: window.attachedSheet ?? window, autosaveName: autosaveName) { close in
            GitErrorDialog(
                title: title,
                message: message,
                icon: nil,
                detailsTitle: AppLocalization.text("toolbarButtons.dialog.details"),
                details: content,
                close: close,
                chooseAnother: nil
            )
        }
    }

    /// 让工具栏里的自定义按钮跟上按钮的现状。
    ///
    /// 同一标识的工具栏同步增删，别的窗口已经移除的项在本窗口里也已不在，本窗口只处理自己工具栏里还有的项；从后往前删，前面的下标不变。
    private func updateCustomButtonItems() {
        guard let toolbar = window?.toolbar else {
            return
        }

        for index in toolbar.items.indices.reversed() {
            let item = toolbar.items[index]

            guard let id = RepositoryToolbar.customButtonID(of: item.itemIdentifier) else {
                continue
            }

            guard let button = toolbarButtons.button(id) else {
                toolbar.removeItem(at: index)
                continue
            }

            configure(item, with: button)
        }
    }
}
