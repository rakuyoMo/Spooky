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

    /// 同一位置只有一个书签；打开过的按最近打开时间排在前面，没打开过的不算最近。
    /// Clear Menu 只清空最近打开列表：书签与各自的打开时间都在，重新读取偏好后仍是空的；之后打开的仓库照常进入列表。
    @Test("加入不重复，按打开时间列出最近打开，清空时书签保留")
    func recentlyOpened() throws {
        let (defaults, directory) = try Self.defaults()
        defer { try? FileManager.default.removeItem(at: directory) }

        let bookmarks = RepositoryBookmarks(defaults: defaults)
        let first = RepositoryLocation.local(path: "/tmp/first")
        let second = RepositoryLocation.remote(host: "spooky-test", path: "/srv/second")
        let never = RepositoryLocation.local(path: "/tmp/never")

        let id = bookmarks.add(first)
        #expect(bookmarks.add(first) == id)
        bookmarks.add(never)

        bookmarks.recordOpened(first, at: Date(timeIntervalSince1970: 100))
        bookmarks.recordOpened(second, at: Date(timeIntervalSince1970: 200))

        #expect(bookmarks.repositories.compactMap(\.location) == [first, never, second])
        #expect(bookmarks.recentlyOpened.compactMap(\.location) == [second, first])

        // 清空最近打开列表，书签与打开时间都在
        bookmarks.clearRecentlyOpened(at: Date(timeIntervalSince1970: 300))
        #expect(bookmarks.recentlyOpened.isEmpty)
        #expect(bookmarks.repositories.compactMap(\.location) == [first, never, second])
        #expect(bookmarks.bookmark(for: first)?.lastOpened == Date(timeIntervalSince1970: 100))
        #expect(RepositoryBookmarks(defaults: defaults).recentlyOpened.isEmpty)

        // 清空时间之后再打开的仓库重新出现在列表里
        bookmarks.recordOpened(first, at: Date(timeIntervalSince1970: 400))
        #expect(bookmarks.recentlyOpened.compactMap(\.location) == [first])
    }

    /// 移进文件夹保持原来的先后；文件夹不能移进它自己或它里面的文件夹；排序只排一层。
    @Test("文件夹、移动与按名称排序")
    func foldersMoveAndSort() throws {
        let (defaults, directory) = try Self.defaults()
        defer { try? FileManager.default.removeItem(at: directory) }

        let bookmarks = RepositoryBookmarks(defaults: defaults)
        let b10 = bookmarks.add(.local(path: "/tmp/b10"))
        let b9 = bookmarks.add(.local(path: "/tmp/b9"))
        let alpha = bookmarks.add(.local(path: "/tmp/alpha"))
        let outer = bookmarks.addFolder(named: "Outer")
        let inner = bookmarks.addFolder(named: "Inner", into: outer)

        bookmarks.move([b10, b9], into: outer, at: 0)
        #expect(bookmarks.items.children(of: outer).map(\.id) == [b10, b9, inner])
        #expect(bookmarks.parent(of: b9) == outer)

        #expect(!bookmarks.canMove([outer], into: outer))
        #expect(!bookmarks.canMove([outer], into: inner))
        #expect(!bookmarks.canMove([alpha], into: b9))
        #expect(bookmarks.canMove([inner], into: nil))

        // 数字按数值比较，b9 排在 b10 前面；外层的书签不受影响
        bookmarks.sortChildren(of: outer)
        #expect(bookmarks.items.children(of: outer).map(\.name) == ["b9", "b10", "Inner"])
        #expect(bookmarks.items.map(\.id) == [alpha, outer])

        // 持久化的是整棵树
        #expect(RepositoryBookmarks(defaults: defaults).items == bookmarks.items)
    }

    /// 改名去掉首尾空白，空名字不接受；书签指向子目录时改指向工作区根目录：没改过的名字随之更新，改过的保留，
    /// 根目录已有书签时不动；删除文件夹连同里面的书签，失效标记一并清掉。
    @Test("改名、改指向工作区根目录、删除与失效标记")
    func renameRelocateAndDelete() throws {
        let (defaults, directory) = try Self.defaults()
        defer { try? FileManager.default.removeItem(at: directory) }

        let bookmarks = RepositoryBookmarks(defaults: defaults)
        let gone = RepositoryLocation.local(path: "/tmp/gone")
        let folder = bookmarks.addFolder(named: "Group")
        let repository = bookmarks.add(gone, into: folder)

        bookmarks.rename(repository, to: "  工作 仓库  ")
        bookmarks.rename(repository, to: "   ")
        #expect(bookmarks.bookmark(repository)?.name == "工作 仓库")

        // 指向子目录的书签改指向工作区根目录
        let nested = RepositoryLocation.local(path: "/tmp/app/Sources")
        let root = RepositoryLocation.local(path: "/tmp/app")
        let renamedNested = RepositoryLocation.local(path: "/tmp/tool/docs")
        let id = bookmarks.add(nested)
        let renamed = bookmarks.add(renamedNested)
        bookmarks.rename(renamed, to: "Tool")

        bookmarks.relocate(nested, to: root)
        bookmarks.relocate(renamedNested, to: .local(path: "/tmp/tool"))

        #expect(bookmarks.bookmark(id)?.location == root)
        #expect(bookmarks.bookmark(id)?.name == "app")
        #expect(bookmarks.bookmark(renamed)?.name == "Tool")

        // 根目录已有书签时，指向子目录的书签保持原样
        let other = bookmarks.add(.local(path: "/tmp/app/Tests"))
        bookmarks.relocate(.local(path: "/tmp/app/Tests"), to: root)
        #expect(bookmarks.bookmark(other)?.location == .local(path: "/tmp/app/Tests"))

        // 不在书签里的位置不做标记
        bookmarks.markMissing(.local(path: "/tmp/unknown"))
        bookmarks.markMissing(gone)
        #expect(bookmarks.missing == [gone])

        // 删除文件夹连同里面的书签与失效标记
        bookmarks.delete([folder])
        #expect(bookmarks.items.map(\.id) == [id, renamed, other])
        #expect(bookmarks.missing.isEmpty)
    }

    /// 失效的书签只靠灰色名称与警告图标标出，VoiceOver 把警告图标读作 “Unavailable”；丢失页说明里的本机路径缩写主目录。
    @Test("失效书签的行与丢失页的说明")
    func missingPresentation() throws {
        let (defaults, directory) = try Self.defaults()
        defer { try? FileManager.default.removeItem(at: directory) }

        let bookmarks = RepositoryBookmarks(defaults: defaults)
        let home = NSHomeDirectory()
        let gone = RepositoryLocation.local(path: home + "/Projects/gone")
        let bookmark = try #require(bookmarks.bookmark(bookmarks.add(gone)))
        let unavailable = AppLocalization.text("repositories.unavailableShort")

        let cell = BookmarkCellView(frame: NSRect(x: 0, y: 0, width: 260, height: 24))
        cell.configure(bookmark, isMissing: true)

        #expect(!Self.texts(in: cell).contains(unavailable))
        #expect(cell.textField?.textColor == .disabledControlTextColor)
        #expect(Self.visibleImageDescriptions(in: cell).contains(unavailable))

        cell.configure(bookmark, isMissing: false)
        #expect(!Self.visibleImageDescriptions(in: cell).contains(unavailable))

        // 本机仓库写 “~/…”；服务器仓库写 “<别名>:<路径>”，服务器路径不缩写
        let session = RepositorySession()

        let local = MissingRepositoryView(
            location: gone,
            reason: .notFound,
            session: session,
            refresh: { },
            close: { }
        )

        let remote = MissingRepositoryView(
            location: .remote(host: "spooky-test", path: home + "/repo"),
            reason: .notFound,
            session: session,
            refresh: { },
            close: { }
        )

        #expect(local.message == AppLocalization.text("missing.message", "~/Projects/gone"))
        #expect(remote.message == AppLocalization.text("missing.message", "spooky-test:" + home + "/repo"))
    }

    /// 右键菜单的标题带书签的显示名；本机与服务器仓库都有 Show in Finder 与 Copy Path 两项，文件夹书签不可用；
    /// 本机仓库的目录不存在时 Finder 与终端两项不可用、复制路径照样可用，删除不询问、直接去掉书签。
    @Test("书签的右键菜单，目录不存在时的删除")
    func goneDirectory() throws {
        let (defaults, directory) = try Self.defaults()
        defer { try? FileManager.default.removeItem(at: directory) }

        let presentURL = directory.appending(path: "present")
        try FileManager.default.createDirectory(at: presentURL, withIntermediateDirectories: true)

        let bookmarks = RepositoryBookmarks(defaults: defaults)
        let present = bookmarks.add(.local(path: presentURL.path))
        let gone = bookmarks.add(.local(path: directory.appending(path: "gone").path))
        let manager = RepositoryManagerController(bookmarks: bookmarks, session: RepositorySession())
        let sidebar = BookmarkSidebarController(manager: manager)

        // 标题里的名字已填好，不是 “(null)”
        let presentItems = sidebar.singleItems(for: try #require(bookmarks.bookmark(present)))
        #expect(presentItems.first?.title == AppLocalization.text("bookmarks.open", "present"))

        // 目录还在时只有排序子项不可用；目录不在时 Finder 与终端也不可用
        let goneItems = sidebar.singleItems(for: try #require(bookmarks.bookmark(gone)))
        let sortChildren = AppLocalization.text("bookmarks.sortChildren")

        #expect(Self.disabledTitles(presentItems) == [sortChildren])

        #expect(
            Self.disabledTitles(goneItems) == [
                AppLocalization.text("action.revealFinder"),
                AppLocalization.text("action.openTerminal"),
                sortChildren,
            ]
        )

        // 目录还在的书签要先询问，仓库管理没有窗口时询问出不来，书签都保留
        manager.confirmDelete([gone, present])
        #expect(bookmarks.items.count == 2)

        // 只删目录不在的书签时直接删除
        manager.confirmDelete([gone])
        #expect(bookmarks.bookmark(gone) == nil)
        #expect(bookmarks.bookmark(present) != nil)

        // Show in Finder、Copy Path 与 Open in Terminal 依次排在一组，服务器仓库同样都有、都可用
        let locate = [
            AppLocalization.text("action.revealFinder"),
            AppLocalization.text("action.copyPath"),
            AppLocalization.text("action.openTerminal"),
        ]

        let server = bookmarks.add(.remote(host: "spooky-test", path: "/srv/repo"))
        let serverItems = sidebar.singleItems(for: try #require(bookmarks.bookmark(server)))

        #expect(Array(presentItems.map(\.title)[3 ..< 6]) == locate)
        #expect(Array(serverItems.map(\.title)[3 ..< 6]) == locate)
        #expect(Self.disabledTitles(serverItems) == [sortChildren])

        // 文件夹书签的这三项都不可用
        let folder = bookmarks.addFolder(named: "Work")
        let folderItems = sidebar.singleItems(for: try #require(bookmarks.bookmark(folder)))
        #expect(Set(locate).isSubset(of: Self.disabledTitles(folderItems)))
    }

    /// 扫描结果按机器分组、本机在前；没点过表头时保持找到的顺序，点了表头只在每台主机的组内排序。
    @Test("扫描结果在每台主机的分组内排序")
    func scanResultOrder() {
        let results: [RepositoryLocation] = [
            .local(path: "/tmp/b2"),
            .remote(host: "spooky-test", path: "/srv/zeta"),
            .local(path: "/tmp/b10"),
            .remote(host: "spooky-test", path: "/srv/Alpha"),
            .local(path: "/tmp/b1"),
        ]

        let selected: Set<RepositoryLocation> = [results[2], results[3]]

        let found = ScanRepositoriesDialog.groups(of: results, selected: selected, sortOrder: [])

        #expect(found.map(\.title) == [AppLocalization.text("clone.machine.local"), "spooky-test"])

        #expect(
            found.map { $0.rows.map(\.name) } == [
                ["b2", "b10", "b1"],
                ["spooky-test:zeta", "spooky-test:Alpha"],
            ]
        )

        // Name 列按名字排，数字按数值、不分大小写
        let byName = ScanRepositoriesDialog.groups(
            of: results,
            selected: selected,
            sortOrder: [KeyPathComparator(\ScanResult.name, comparator: .localizedStandard)]
        )

        #expect(
            byName.map { $0.rows.map(\.name) } == [
                ["b1", "b2", "b10"],
                ["spooky-test:Alpha", "spooky-test:zeta"],
            ]
        )

        // 勾选列把勾选的排在前面
        let bySelection = ScanRepositoriesDialog.groups(
            of: results,
            selected: selected,
            sortOrder: [KeyPathComparator(\ScanResult.selectionRank)]
        )

        #expect(
            bySelection.map { $0.rows.map(\.name) } == [
                ["b10", "b2", "b1"],
                ["spooky-test:Alpha", "spooky-test:zeta"],
            ]
        )
    }

    /// 详情里的时间只在今天写相对的日子，其它日子都写长日期加时间。
    @Test("书签详情的日期写法")
    func detailDateText() throws {
        let absolute = DateFormatter()
        absolute.dateStyle = .long
        absolute.timeStyle = .short

        let now = Date()
        let yesterday = try #require(Calendar.current.date(byAdding: .day, value: -1, to: now))

        #expect(BookmarkRepositoryDetailView.dateText(now) != absolute.string(from: now))
        #expect(BookmarkRepositoryDetailView.dateText(yesterday) == absolute.string(from: yesterday))
    }
}

// MARK: - Helpers

extension RepositoryBookmarksTests {
    /// 菜单项里不可用的那些的标题，分隔线不算。
    private static func disabledTitles(_ items: [NSMenuItem]) -> [String] {
        items
            .filter { !$0.isSeparatorItem && !$0.isEnabled }
            .map(\.title)
    }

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
