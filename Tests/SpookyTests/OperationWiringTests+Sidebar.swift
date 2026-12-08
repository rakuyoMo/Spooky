import AppKit
import SwiftUI
import Testing
import TestSupport

@testable import Spooky
@testable import SpookyMacAdapters

// MARK: - Sidebar Menus

extension OperationWiringTests { }

// MARK: - HostedMenu

/// SwiftUI 菜单内容转成的 AppKit 菜单，按标题、⌥ 备选与可用状态检查。
@MainActor
struct HostedMenu {
    /// 转成的菜单。
    let menu: NSMenu

    /// 各项标题；分隔线为空字符串。
    var titles: [String] {
        menu.items.map { $0.isSeparatorItem ? "" : $0.title }
    }

    /// 各项是否为按住 ⌥ 时替换上一项的备选项。
    var alternates: [Bool] {
        menu.items
            .filter { !$0.isSeparatorItem }
            .map { $0.isAlternate && $0.keyEquivalentModifierMask == .option }
    }

    /// 各项是否可用。
    var enabled: [Bool] {
        menu.items.filter { !$0.isSeparatorItem }.map(\.isEnabled)
    }

    /// 由菜单内容生成。
    init(_ content: some View) {
        menu = NSHostingMenu(rootView: content)
        menu.update()
    }

    /// 标题相同的第一项。
    func item(_ title: String) -> NSMenuItem? {
        menu.items.first { $0.title == title }
    }

    /// 选中标题相同的一项；直接调用菜单项的动作，不经过菜单的跟踪。
    func perform(_ title: String) {
        guard let index = menu.items.firstIndex(where: { $0.title == title }) else {
            Issue.record("找不到菜单项：\(title)")
            return
        }

        let item = menu.items[index]

        if let action = item.action, let target = item.target as AnyObject? {
            _ = target.perform(action, with: item)
        }
    }
}

// MARK: - Fixture Branches

extension OperationWiringTests.Fixture {
    /// 当前分支 main、本地分支 side 与 main 跟踪的 origin/main。
    @MainActor
    func branches() throws -> (
        main: RepositoryReference,
        side: RepositoryReference,
        upstream: RepositoryReference
    ) {
        let branches = session.history.branches

        return (
            try #require(branches.first { $0.id == "refs/heads/main" }),
            try #require(branches.first { $0.id == "refs/heads/side" }),
            try #require(branches.first { $0.id == "refs/remotes/origin/main" })
        )
    }
}
