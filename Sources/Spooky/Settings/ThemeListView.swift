import AppKit
import SpookyDomain
import SwiftUI

// MARK: - ThemeListView

/// 主题列表：不允许空选，选中的主题即当前外观使用的主题。
///
/// 右键可以复制主题或定位其文件。非内置主题可以在行内改名，主题文件可以拖入、拖出。
struct ThemeListView: NSViewRepresentable {
    /// 右键菜单按点按位置取主题，回车键开始改名。
    final class ThemeTableView: NSTableView {
        /// 开始改名所选主题。
        var beginRename: (() -> Void)?

        /// 从指针下的行取得菜单，菜单操作与当前选中的行无关。
        override func menu(for event: NSEvent) -> NSMenu? {
            let point = convert(event.locationInWindow, from: nil)
            return (delegate as? ThemeListCoordinator)?.contextMenu(for: row(at: point))
        }

        /// 回车与小键盘 Enter 是行内改名的键盘入口。
        override func keyDown(with event: NSEvent) {
            let isReturn = [36, 76].contains(event.keyCode)
            let plain = event.modifierFlags.isDisjoint(with: [.command, .option, .control, .shift])

            guard isReturn, plain, let beginRename else {
                super.keyDown(with: event)

                return
            }

            beginRename()
        }
    }

    /// 主题列表的行：与下一行之间画一条从左边 18 pt 起的分隔线，最后一行下面不画。
    final class ThemeRowView: NSTableRowView {
        /// 是否在底边画分隔线。
        var drawsSeparator = false

        /// 先画系统的行背景，再画分隔线。
        override func drawBackground(in dirtyRect: NSRect) {
            super.drawBackground(in: dirtyRect)

            guard drawsSeparator else {
                return
            }

            NSColor.separatorColor.setFill()

            // 分隔线是半透明的系统色，叠在行背景上画。
            NSRect(
                x: 18,
                y: isFlipped ? bounds.maxY - 1 : bounds.minY,
                width: bounds.width - 18,
                height: 1
            )
            .fill(using: .sourceOver)
        }
    }

    /// 主题存储。
    let store: ThemeStore

    /// 列表内容，取自存储；名称或顺序变化时重载表格。
    let themes: [TextTheme]

    /// 当前外观的所选主题。
    let selectedID: String

    /// 是否为深色外观：选中的行写入这一外观的主题选择。
    let dark: Bool

    /// 刚新建、要立即进入改名的主题；进入改名后清空。
    @Binding
    var renameRequest: String?

    /// 建立表格委托。
    func makeCoordinator() -> ThemeListCoordinator { ThemeListCoordinator(self) }

    /// 单列、无表头的表格，接受文件拖入，可向其它 App 拖出。
    func makeNSView(context: Context) -> NSScrollView {
        let coordinator = context.coordinator
        let table = ThemeTableView()
        table.addTableColumn(NSTableColumn(identifier: .init("name")))
        table.headerView = nil
        table.style = .fullWidth

        // 每行 24 pt，行与行之间不留间隙，分隔线由行自己画。
        table.rowSizeStyle = .custom
        table.rowHeight = 24
        table.intercellSpacing = .zero

        // 始终选中一行：选中的就是当前外观的主题。
        table.allowsEmptySelection = false
        table.allowsMultipleSelection = false
        table.dataSource = coordinator
        table.delegate = coordinator

        // 拖入主题文件导入，拖出到其它 App 导出。
        table.registerForDraggedTypes([.fileURL])
        table.setDraggingSourceOperationMask(.copy, forLocal: false)

        table.setAccessibilityLabel(AppLocalization.text("settings.themes"))
        table.beginRename = { [weak coordinator] in coordinator?.beginRename() }

        let scroll = NSScrollView()
        scroll.documentView = table
        scroll.hasVerticalScroller = true
        scroll.drawsBackground = false

        coordinator.table = table
        coordinator.update(self)
        return scroll
    }

    /// 同步列表内容与所选行。
    func updateNSView(_: NSScrollView, context: Context) {
        context.coordinator.update(self)
    }
}

// MARK: - ThemeListCoordinator

/// 主题列表的数据源与委托：选择、改名、右键菜单与拖放。
@MainActor
final class ThemeListCoordinator: NSObject, NSTableViewDataSource, NSTableViewDelegate, NSTextFieldDelegate {
    /// 当前 SwiftUI 输入。
    private var parent: ThemeListView

    /// 原生表格。
    weak var table: NSTableView?

    /// 已显示的主题标识与名称，决定是否重载。
    private var displayed: [[String]] = []

    /// 程序同步选区时忽略表格的选择通知，避免写回外观选择。
    private var isUpdating = false

    /// 已经开始改名的新建请求，清空请求之前再次同步时不重复进入改名。
    private var handledRename: String?

    /// 开始行内改名时冻结捕获的原主题快照，供提交改名时校验并发冲突。
    private var renamingTheme: TextTheme?

    /// 建立与 SwiftUI 输入的绑定。
    init(_ parent: ThemeListView) {
        self.parent = parent
    }

    /// 名称或顺序变化时重载，再把选区移到当前外观的所选主题；列表里没有它时不选中任何行。
    ///
    /// 选中的是刚新建的主题时，接着进入改名。
    func update(_ parent: ThemeListView) {
        self.parent = parent

        guard let table else {
            return
        }

        isUpdating = true
        defer { isUpdating = false }

        let rows = parent.themes.map { [$0.id, $0.name] }

        if rows != displayed {
            displayed = rows
            table.reloadData()
        }

        // 当前外观用的是资源里的版本时，它不在列表里，不能让别的行显得被选中。
        guard let row = parent.themes.firstIndex(where: { $0.id == parent.selectedID }) else {
            table.selectRowIndexes(IndexSet(), byExtendingSelection: false)
            return
        }

        if table.selectedRow != row {
            table.selectRowIndexes(IndexSet(integer: row), byExtendingSelection: false)
            table.scrollRowToVisible(row)
        }

        // 新建的主题选中后立即进入改名；请求在视图更新之外清空，期间再次同步时不重复处理。
        if
            let request = parent.renameRequest,
            request == parent.selectedID,
            request != handledRename
        {
            handledRename = request

            Task { @MainActor [weak self] in
                parent.renameRequest = nil
                self?.beginRename()
            }
        }
    }

    /// 开始改名所选的主题；内置主题不能改名，不进入编辑。
    func beginRename() {
        guard
            let table,
            parent.themes.indices.contains(table.selectedRow),
            !parent.store.isPreset(parent.themes[table.selectedRow])
        else { return }

        renamingTheme = parent.themes[table.selectedRow]
        table.editColumn(0, row: table.selectedRow, with: nil, select: true)
    }

    /// 为点按的主题生成菜单，空白处不弹菜单。
    func contextMenu(for row: Int) -> NSMenu? {
        guard parent.themes.indices.contains(row) else {
            return nil
        }

        // 菜单打开后列表仍可能刷新，动作按主题标识定位文件。
        let identifier = parent.themes[row].id
        let menu = NSMenu()

        for (key, action) in [
            ("themes.duplicate", #selector(duplicateTheme(_:))),
            ("action.revealFinder", #selector(revealTheme(_:))),
        ] {
            let item = menu.addItem(withTitle: AppLocalization.text(key), action: action, keyEquivalent: "")
            item.target = self
            item.representedObject = identifier
        }

        return menu
    }

    /// 行数即主题数。
    func numberOfRows(in _: NSTableView) -> Int { parent.themes.count }

    /// 最后一行以外的行在底边画分隔线。
    func tableView(_: NSTableView, rowViewForRow row: Int) -> NSTableRowView? {
        let view = ThemeListView.ThemeRowView()
        view.drawsSeparator = row < parent.themes.count - 1
        return view
    }

    /// 每行一个名称文本框，内置主题的不可编辑。
    func tableView(_ tableView: NSTableView, viewFor _: NSTableColumn?, row: Int) -> NSView? {
        guard parent.themes.indices.contains(row) else {
            return nil
        }

        let theme = parent.themes[row]
        let identifier = NSUserInterfaceItemIdentifier("theme-name")
        let cell = tableView.makeView(withIdentifier: identifier, owner: nil) as? NSTableCellView
            ?? Self.makeCell(identifier)

        cell.textField?.stringValue = theme.name

        // 内置主题不能改名，点名称不进入编辑；复用的单元格可能来自可改名的行，可选中与可编辑一起设。
        let renamable = !parent.store.isPreset(theme)
        cell.textField?.isEditable = renamable
        cell.textField?.isSelectable = renamable
        cell.textField?.delegate = self

        return cell
    }

    /// 用户点选的行设为当前外观的主题。
    func tableViewSelectionDidChange(_: Notification) {
        guard
            !isUpdating,
            let table,
            parent.themes.indices.contains(table.selectedRow)
        else { return }

        parent.store.select(parent.themes[table.selectedRow].id, dark: parent.dark)
    }

    /// 用户点选文本框进入行内改名时冻结当前行的主题快照。
    func controlTextDidBeginEditing(_ notification: Notification) {
        guard
            let field = notification.object as? NSTextField,
            let table,
            parent.themes.indices.contains(table.row(for: field))
        else { return }

        let theme = parent.themes[table.row(for: field)]

        if renamingTheme?.id != theme.id {
            renamingTheme = theme
        }
    }

    /// 结束行内编辑时改名；名称为空、未变或被占用时恢复原名，被占用另行提示。
    ///
    /// 改名的是当前外观选中的主题，改名后明确记下这一选择：按名称回退的规则不会因为它改了名而换成别的主题。
    func controlTextDidEndEditing(_ notification: Notification) {
        guard
            let field = notification.object as? NSTextField,
            let table,
            parent.themes.indices.contains(table.row(for: field))
        else {
            renamingTheme = nil
            return
        }

        let current = parent.themes[table.row(for: field)]
        let baseTheme = (renamingTheme?.id == current.id ? renamingTheme : nil) ?? current
        renamingTheme = nil
        let identifier = baseTheme.id

        do {
            try parent.store.rename(from: baseTheme, to: field.stringValue)
            parent.store.select(identifier, dark: parent.dark)
        } catch {
            let window = table.window
            Task {
                await ThemeTransfer.report(error, titleKey: "themes.error.rename", file: nil, window: window)
            }
        }

        // 文本框显示存储里的实际名称，改名没有生效时回到原名。
        field.stringValue = parent.store.themes.first { $0.id == identifier }?.name ?? field.stringValue
    }

    /// 行拖出时提供文件承诺，放到 Finder 后写出主题文件。
    func tableView(_: NSTableView, pasteboardWriterForRow row: Int) -> (any NSPasteboardWriting)? {
        guard parent.themes.indices.contains(row) else {
            return nil
        }

        let provider = NSFilePromiseProvider(fileType: TextTheme.fileType.identifier, delegate: self)
        provider.userInfo = parent.themes[row]
        return provider
    }

    /// 只接受主题文件，落点是整张列表。
    func tableView(
        _ tableView: NSTableView,
        validateDrop info: any NSDraggingInfo,
        proposedRow _: Int,
        proposedDropOperation _: NSTableView.DropOperation
    ) -> NSDragOperation {
        guard !Self.themeFiles(in: info).isEmpty else {
            return []
        }

        tableView.setDropRow(-1, dropOperation: .on)
        return .copy
    }

    /// 拖放结束后再逐个导入，覆盖确认不阻塞拖放会话。
    func tableView(
        _ tableView: NSTableView,
        acceptDrop info: any NSDraggingInfo,
        row _: Int,
        dropOperation _: NSTableView.DropOperation
    ) -> Bool {
        let urls = Self.themeFiles(in: info)

        guard !urls.isEmpty else {
            return false
        }

        let store = parent.store
        let window = tableView.window
        Task { await ThemeTransfer.importThemes(urls, into: store, window: window) }
        return true
    }
}

// MARK: NSFilePromiseProviderDelegate

extension ThemeListCoordinator: NSFilePromiseProviderDelegate {
    /// 导出的文件名取主题名称。
    nonisolated func filePromiseProvider(_ provider: NSFilePromiseProvider, fileNameForType _: String) -> String {
        (provider.userInfo as? TextTheme).map { TextTheme.fileName(for: $0.name) } ?? ""
    }

    /// 在主队列写出文件，写入失败时可以直接弹出提示。
    nonisolated func operationQueue(for _: NSFilePromiseProvider) -> OperationQueue { .main }

    /// 把拖出的主题写到 Finder 给的路径。
    nonisolated func filePromiseProvider(
        _ provider: NSFilePromiseProvider,
        writePromiseTo url: URL,
        completionHandler: @escaping (Error?) -> Void
    ) {
        guard let theme = provider.userInfo as? TextTheme else {
            completionHandler(CocoaError(.fileWriteUnknown))
            return
        }

        // 文件承诺的操作队列是主队列，可以直接调用界面代码。
        let error = MainActor.assumeIsolated { ThemeTransfer.writePromise(theme, to: url) }
        completionHandler(error)
    }
}

// MARK: - Helpers

extension ThemeListCoordinator {
    /// 拖动信息里的主题文件，按扩展名识别。
    private static func themeFiles(in info: any NSDraggingInfo) -> [URL] {
        let items = info.draggingPasteboard.pasteboardItems ?? []

        return items
            .compactMap { $0.string(forType: .fileURL).flatMap { URL(string: $0) } }
            .filter { $0.isFileURL && $0.pathExtension.lowercased() == TextTheme.fileExtension }
    }

    /// 单元格：一行系统字体 13 pt 的名称，距列表左边 15 pt，过长时截断末尾；能否编辑由显示的主题决定。
    private static func makeCell(_ identifier: NSUserInterfaceItemIdentifier) -> NSTableCellView {
        let field = NSTextField(labelWithString: "")
        field.font = .systemFont(ofSize: 13)
        field.lineBreakMode = .byTruncatingTail
        field.translatesAutoresizingMaskIntoConstraints = false

        let cell = NSTableCellView()
        cell.identifier = identifier
        cell.textField = field
        cell.addSubview(field)

        NSLayoutConstraint.activate([
            // 单元格本身距行的左边 6 pt，名称距列表左边 15 pt。
            field.leadingAnchor.constraint(equalTo: cell.leadingAnchor, constant: 9),
            field.trailingAnchor.constraint(equalTo: cell.trailingAnchor, constant: -4),
            field.centerYAnchor.constraint(equalTo: cell.centerYAnchor),
        ])

        return cell
    }

    /// 从右键所在主题创建副本并选中，写入失败时在设置窗口提示。
    @objc
    private func duplicateTheme(_ sender: NSMenuItem) {
        guard let identifier = sender.representedObject as? String else {
            return
        }

        do {
            try parent.store.duplicate(identifier, dark: parent.dark)
        } catch {
            let window = table?.window
            Task {
                await ThemeTransfer.report(error, titleKey: "themes.error.save", file: nil, window: window)
            }
        }
    }

    /// 在访达中选中右键所在主题的实际文件。
    @objc
    private func revealTheme(_ sender: NSMenuItem) {
        guard
            let identifier = sender.representedObject as? String,
            let url = parent.store.fileURL(for: identifier)
        else { return }

        NSWorkspace.shared.activateFileViewerSelecting([url])
    }
}
