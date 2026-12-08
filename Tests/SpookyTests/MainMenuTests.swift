import AppKit
import Foundation
import Testing

@testable import Spooky
@testable import SpookyMacAdapters

// MARK: - MainMenuTests

/// 主菜单的结构：应用菜单的 Services，Edit 菜单的系统项、分组与子菜单，Repository、Working Copy、View 与 Window 菜单的
/// 标题、分组与快捷键，Diff 视图、Diff 上下文行数与窗口版式的入口，以及 Open Recent 的标题与 Clear Menu、变更集菜单的全局阈值。
///
/// 系统会往 Edit 与 Window 菜单里自己插入分隔线和项，这里只核对 Spooky 加的项与分隔线，不断言菜单的总项数。
@MainActor
struct MainMenuTests { }

// MARK: - Diff View Menu

extension MainMenuTests {
    /// 同一个仓库窗口依次核对：没有设置过偏好时勾在单栏；选中一项后偏好里记下的是这种视图的原始值，Diff 的宿主读的就是它，
    /// 勾随之换到这一项；窗口显示仓库管理时两项都不可用。
    @Test("Diff 视图菜单的勾选、写入与可用性")
    func diffViewMenu() async throws {
        let fixture = try await NavigationTests.makeWindow()

        // 视图偏好是所有窗口共用的标准偏好，测完恢复；清掉或写入之后到恢复之前不等待，别的测试的 Diff 读不到它
        let saved = UserDefaults.standard.object(forKey: DiffViewMode.preferenceKey)

        defer {
            UserDefaults.standard.set(saved, forKey: DiffViewMode.preferenceKey)
            fixture.close()
        }

        let controller = fixture.controller
        fixture.coordinator.configureMenu()

        let items = try #require(Self.item("diff.viewMenu", in: Self.topMenu("menu.view")).submenu).items
        let unified = try #require(items.first)
        let sideBySide = try #require(items.last)

        // 没有设置过：两项都可用，勾在单栏
        UserDefaults.standard.removeObject(forKey: DiffViewMode.preferenceKey)

        #expect(items.allSatisfy(controller.validateUserInterfaceItem))
        #expect(items.map(\.state) == [.on, .off])

        // 选两栏：偏好里记下它的原始值，勾换到两栏
        controller.setDiffViewMode(sideBySide)

        #expect(UserDefaults.standard.string(forKey: DiffViewMode.preferenceKey) == DiffViewMode.sideBySide.rawValue)
        #expect(items.allSatisfy(controller.validateUserInterfaceItem))
        #expect(items.map(\.state) == [.off, .on])

        // 选回单栏：偏好与勾都回到单栏
        controller.setDiffViewMode(unified)

        #expect(UserDefaults.standard.string(forKey: DiffViewMode.preferenceKey) == DiffViewMode.unified.rawValue)
        #expect(items.allSatisfy(controller.validateUserInterfaceItem))
        #expect(items.map(\.state) == [.on, .off])

        // 仓库管理里没有 Diff，两项都不可用
        controller.showRepositories()

        #expect(items.allSatisfy { !controller.validateUserInterfaceItem($0) })
    }
}

// MARK: - Helpers

extension MainMenuTests {

    /// 主菜单里标题为某个资源键的顶层菜单。
    private static func topMenu(_ key: String) throws -> NSMenu {
        try #require(NSApp.mainMenu?.items.first { $0.title == AppLocalization.text(key) }?.submenu)
    }

    /// 菜单里标题为某个资源键的项。
    private static func item(_ key: String, in menu: NSMenu) throws -> NSMenuItem {
        try #require(menu.items.first { $0.title == AppLocalization.text(key) })
    }

    /// 菜单与它全部子菜单里的项。
    private static func allItems(in menu: NSMenu) -> [NSMenuItem] {
        menu.items.flatMap { [$0] + ($0.submenu.map(allItems) ?? []) }
    }

}
