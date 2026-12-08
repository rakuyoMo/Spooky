import AppKit
import Foundation
import Testing
import TestSupport

@testable import Spooky
@testable import SpookyMacAdapters

// MARK: - Toolbar

extension WindowChromeTests {
    /// 工具栏搜索结束编辑时交出焦点，当前搜索词仍用于过滤。
    @Test("Esc 退出工具栏搜索并保留搜索词")
    func escapeEndsToolbarSearch() async throws {
        let fixture = try await NavigationTests.makeWindow(isolatesToolbar: true)
        defer { fixture.close() }

        let controller = fixture.controller
        let window = try #require(controller.window)
        let toolbar = try #require(window.toolbar)
        let item = try #require(Self.item(RepositoryToolbar.search, in: controller) as? NSSearchToolbarItem)
        let search = item.searchField

        // 单独给搜索框留出空间，在后台窗口里直接设置第一响应者。
        for index in toolbar.items.indices.reversed() where toolbar.items[index] !== item {
            toolbar.removeItem(at: index)
        }

        window.contentView?.superview?.layoutSubtreeIfNeeded()
        try #require(search.window === window)

        search.stringValue = "a.txt"
        search.sendAction(search.action, to: search.target)

        try #require(window.makeFirstResponder(search))
        let editor = try #require(search.currentEditor())
        try #require(window.firstResponder === editor)

        // 让窗口把 Esc 交给当前的工具栏搜索框处理。
        try RepositoryFocusTests.press(keyCode: 53, function: 0x1B, in: window)

        #expect(window.firstResponder !== editor)
        #expect(search.stringValue == "a.txt")
        #expect(controller.session.searchText == "a.txt")
    }

}

// MARK: - Helpers

extension WindowChromeTests {
    /// 窗口工具栏里的项；不在工具栏里的按标识新建一个，与自定义面板里拖进来的相同。
    static func item(
        _ identifier: NSToolbarItem.Identifier,
        in controller: RepositoryWindowController
    ) -> NSToolbarItem? {
        guard let toolbar = controller.window?.toolbar else {
            return nil
        }

        if let item = toolbar.items.first(where: { $0.itemIdentifier == identifier }) {
            return item
        }

        return controller.toolbar(toolbar, itemForItemIdentifier: identifier, willBeInsertedIntoToolbar: true)
    }

    /// 只显示图标时的提示：标签与提示按 “<标签>: <提示>” 的格式连起来。
    static func labeledTip(_ label: String, _ tip: String) -> String {
        AppLocalization.text("toolbar.labeledTip", AppLocalization.text(label), AppLocalization.text(tip))
    }

    /// 一项的提示；分段组按段依次取出。
    static func tips(
        of identifier: NSToolbarItem.Identifier,
        in controller: RepositoryWindowController
    ) -> [String?] {
        guard let item = item(identifier, in: controller) else {
            return []
        }

        return ((item as? NSToolbarItemGroup)?.subitems ?? [item]).map(\.toolTip)
    }
}
