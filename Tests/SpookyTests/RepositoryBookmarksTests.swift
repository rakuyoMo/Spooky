import AppKit
import Foundation
import SpookyMacAdapters
import Testing

@testable import Spooky

// MARK: - RepositoryBookmarksTests

/// 仓库书签：旧记录的迁移、去重与打开时间、最近打开列表的清空、文件夹与手动顺序、改名、改指向工作区根目录与删除、失效标记与失效时的写法、目录不存在时的右键菜单与删除，以及扫描结果的排序。
@MainActor
struct RepositoryBookmarksTests {
    /// 每个用例独立的偏好域与它所在的临时目录；用例结束时删掉目录。
    private static func defaults() throws -> (UserDefaults, URL) {
        let directory = FileManager.default.temporaryDirectory
            .appending(path: "spooky-bookmarks-" + UUID().uuidString)

        return (try #require(UserDefaults(suiteName: directory.appending(path: "defaults").path)), directory)
    }

    /// 已有的最近记录变成同样顺序的书签，旧键随之删除；之后只读新键。
    @Test("旧版本的最近记录迁移成书签")
    func migratesLegacyRecords() throws {
        let (defaults, directory) = try Self.defaults()
        defer { try? FileManager.default.removeItem(at: directory) }

        let locations: [RepositoryLocation] = [
            .remote(host: "spooky-test", path: "/srv/应用 app"),
            .local(path: "/tmp/repo"),
        ]
        defaults.set(try JSONEncoder().encode(locations), forKey: "recentRepositories")

        let bookmarks = RepositoryBookmarks(defaults: defaults)

        #expect(bookmarks.repositories.compactMap(\.location) == locations)
        #expect(bookmarks.repositories.map(\.displayName) == ["spooky-test:应用 app", "repo"])
        #expect(defaults.object(forKey: "recentRepositories") == nil)
        #expect(RepositoryBookmarks(defaults: defaults).items == bookmarks.items)
    }

}

// MARK: - Helpers

extension RepositoryBookmarksTests {

    /// 视图及其全部子视图里文本框显示的文字。
    private static func texts(in view: NSView) -> [String] {
        let own = (view as? NSTextField).map { [$0.stringValue] } ?? []
        return own + view.subviews.flatMap { texts(in: $0) }
    }

    /// 视图及其全部子视图里没有隐藏的图片的辅助功能描述，即 VoiceOver 读出的图片名称。
    private static func visibleImageDescriptions(in view: NSView) -> [String] {
        guard !view.isHidden else {
            return []
        }

        let own = (view as? NSImageView)?.image?.accessibilityDescription.map { [$0] } ?? []
        return own + view.subviews.flatMap { visibleImageDescriptions(in: $0) }
    }
}
