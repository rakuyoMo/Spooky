import AppKit
import Foundation
import SpookyMacAdapters
import SwiftUI
import Testing
import TestSupport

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

    /// 居中分隔符在宽裕容器里让分隔符对齐水平中轴、两侧保持固定间距；在较窄容器里限制偏移范围，不越界也不截断按钮文字。
    @Test("居中分隔符在宽裕与窄容器里的几何对齐")
    func centeredSeparatorRowLayout() throws {
        // 宽裕容器下无论左长还是右长，分隔符中心都对齐容器水平中心，且与左右两项保持 8 pt 间距
        for (leading, trailing) in [
            ("Create Local Repository...", "Scan..."),
            ("New", "Scan Repositories on Disk..."),
        ] {
            let host = Self.makeCenteredRowHost(leading: leading, trailing: trailing, containerWidth: 460)
            let frames = Self.probeFrames(in: host)

            let leadingFrame = try #require(frames["leading"])
            let separatorFrame = try #require(frames["separator"])
            let trailingFrame = try #require(frames["trailing"])
            let rowFrame = try #require(frames["row"])

            #expect(abs(separatorFrame.midX - rowFrame.midX) <= 0.5)
            #expect(abs((separatorFrame.minX - leadingFrame.maxX) - 8) <= 0.5)
            #expect(abs((trailingFrame.minX - separatorFrame.maxX) - 8) <= 0.5)
        }

        // 窄容器（小于对称宽度但大于自然总宽）下，左右两项都不超出容器边界且保持完整理想宽度
        let longLeading = "Create Local Repository..."
        let shortTrailing = "Scan..."
        let idealLeadingWidth = Self.idealTextWidth(longLeading)
        let idealSeparatorWidth = Self.idealTextWidth("·")
        let idealTrailingWidth = Self.idealTextWidth(shortTrailing)

        let naturalWidth = idealLeadingWidth + idealTrailingWidth + 16 + idealSeparatorWidth
        let symmetricWidth = max(idealLeadingWidth, idealTrailingWidth) * 2 + 16 + idealSeparatorWidth
        let narrowWidth = (naturalWidth + symmetricWidth) / 2

        let narrowHost = Self.makeCenteredRowHost(
            leading: longLeading,
            trailing: shortTrailing,
            containerWidth: narrowWidth
        )
        let narrowFrames = Self.probeFrames(in: narrowHost)

        let narrowLeading = try #require(narrowFrames["leading"])
        let narrowSeparator = try #require(narrowFrames["separator"])
        let narrowTrailing = try #require(narrowFrames["trailing"])
        let narrowRow = try #require(narrowFrames["row"])

        #expect(narrowRow.width <= narrowWidth + 0.5)
        #expect(narrowLeading.minX >= narrowRow.minX - 0.5)
        #expect(narrowTrailing.maxX <= narrowRow.maxX + 0.5)
        #expect(abs(narrowLeading.width - idealLeadingWidth) <= 0.5)
        #expect(abs(narrowTrailing.width - idealTrailingWidth) <= 0.5)
        #expect(abs((narrowSeparator.minX - narrowLeading.maxX) - 8) <= 0.5)
        #expect(abs((narrowTrailing.minX - narrowSeparator.maxX) - 8) <= 0.5)
    }

    /// 拖放页在常规宽度下，底部圆点与上方双栏的水平中轴对齐。
    @Test("拖放页底部圆点对齐上方双栏中轴")
    func dropZoneFooterAlignment() throws {
        let (defaults, directory) = try Self.defaults()
        defer { try? FileManager.default.removeItem(at: directory) }

        let bookmarks = RepositoryBookmarks(defaults: defaults)
        let manager = RepositoryManagerController(bookmarks: bookmarks, session: RepositorySession())

        let window = SettingsWindowTests.host(BookmarkDropZoneView(manager: manager))
        defer { window.close() }

        let host = try #require(window.contentView)
        let buttons = SettingsWindowTests.subviews(NSButton.self, in: host)
            .map { $0.convert($0.bounds, to: host) }
            .sorted { $0.minX < $1.minX }

        #expect(buttons.count == 2)

        let leading = try #require(buttons.first)
        let trailing = try #require(buttons.last)
        let dotMidX = (leading.maxX + trailing.minX) / 2

        #expect(trailing.minX > leading.maxX)
        #expect(abs(dotMidX - host.bounds.midX) <= 0.5)
    }

    /// `BookmarkWorktrees` 委托底层 Rust 引擎完成去重、非交互读取、替换 `reader`、`others_of` 过滤与 `reset()` 取消收尾。
    @Test("BookmarkWorktrees 下沉 Rust 引擎去重、动态 reader 与 reset 取消")
    func bookmarkWorktreesDelegation() async throws {
        let (defaults, directory) = try Self.defaults()
        defer { try? FileManager.default.removeItem(at: directory) }

        let repoA = RepositoryLocation.remote(host: "srv", path: "/srv/a")
        let repoB = RepositoryLocation.remote(host: "srv", path: "/srv/b")
        let worktrees = BookmarkWorktrees(defaults: defaults, hosts: HostEngine())

        var readerCalls: [(location: RepositoryLocation, allowsInteraction: Bool)] = []
        var loaded: [RepositoryLocation] = []
        var finished: [RepositoryLocation] = []

        worktrees.onLoad = { loaded.append($0) }
        worktrees.onFinish = { finished.append($0) }

        // 使用 AsyncStream 闸门阻塞第一次读取，验证去重与 reset 取消
        let (gateStream, gateContinuation) = AsyncStream<Void>.makeStream()
        let (startedStream, startedSignal) = AsyncStream<Void>.makeStream()
        worktrees.reader = { location, allowsInteraction in
            readerCalls.append((location, allowsInteraction))
            startedSignal.yield()

            for await _ in gateStream {
                break
            }

            return []
        }

        worktrees.load([repoA, repoA])

        for await _ in startedStream {
            break
        }

        #expect(readerCalls.count == 1)
        #expect(readerCalls.first?.location == repoA)
        #expect(!(readerCalls.first?.allowsInteraction ?? true))
        #expect(worktrees.inFlightCount == 1)

        worktrees.reset()
        #expect(worktrees.inFlightCount == 0)
        #expect(worktrees.lists.isEmpty)

        // 放行被取消的读取并等待 onFinish 回调（不应触发 onLoad 或写入 lists）
        gateContinuation.finish()
        await until { finished.contains(repoA) }
        #expect(worktrees.lists[repoA] == nil)
        #expect(loaded.isEmpty)

        // 替换为快速 reader 后正常完成并按 others_of 过滤（排除 isCurrent 与 isBare）
        worktrees.reader = { location, allowsInteraction in
            readerCalls.append((location, allowsInteraction))

            return [
                Worktree(path: location.path, head: "h1", branch: "refs/heads/main", isMain: true, isCurrent: true),
                Worktree(path: "/srv/bare", head: nil, branch: nil, isMain: false, isCurrent: false, isBare: true),
                Worktree(path: "/srv/wt-10", head: "h2", branch: "refs/heads/feat", isMain: false, isCurrent: false),
                Worktree(path: "/srv/wt-2", head: "h3", branch: "refs/heads/fix", isMain: false, isCurrent: false),
            ]
        }

        worktrees.load([repoB])
        await until { loaded.contains(repoB) && finished.contains(repoB) }

        #expect(worktrees.lists[repoB]?.map(\.path) == ["/srv/wt-2", "/srv/wt-10"])
        #expect(!(readerCalls.last?.allowsInteraction ?? true))
    }
}

// MARK: - Helpers

extension RepositoryBookmarksTests {
    /// 嵌入到 SwiftUI 子视图背后的空白原生视图，用于同步读取排版后的坐标。
    private struct LayoutProbe: NSViewRepresentable {
        /// 标识对应子视图的名称。
        let identifier: String

        /// 创建带标识的原生占位视图。
        func makeNSView(context _: Context) -> NSView {
            let view = NSView()
            view.identifier = NSUserInterfaceItemIdentifier(identifier)
            return view
        }

        /// 占位视图没有需要随状态刷新的内容。
        func updateNSView(_: NSView, context _: Context) { }
    }

    /// 构造给定宽度下承载 `CenteredSeparatorRow` 的宿主视图并完成一次同步排版。
    private static func makeCenteredRowHost(
        leading: String,
        trailing: String,
        containerWidth: CGFloat
    ) -> NSHostingView<AnyView> {
        let content = CenteredSeparatorRow(spacing: 8) {
            Text(verbatim: leading)
                .background(LayoutProbe(identifier: "leading"))

            Text(verbatim: "·")
                .background(LayoutProbe(identifier: "separator"))

            Text(verbatim: trailing)
                .background(LayoutProbe(identifier: "trailing"))
        }
        .background(LayoutProbe(identifier: "row"))
        .frame(width: containerWidth)

        let host = NSHostingView(rootView: AnyView(content))
        host.frame = NSRect(x: 0, y: 0, width: containerWidth, height: 60)
        host.layoutSubtreeIfNeeded()
        return host
    }

    /// 按理想尺寸测量单段文本的渲染宽度。
    private static func idealTextWidth(_ text: String) -> CGFloat {
        let host = NSHostingView(rootView: Text(verbatim: text).fixedSize())
        return host.fittingSize.width
    }

    /// 从宿主视图层级收集各探针视图在宿主坐标系下的矩形。
    private static func probeFrames(in host: NSView) -> [String: CGRect] {
        var result: [String: CGRect] = [:]
        var stack: [NSView] = [host]

        while let view = stack.popLast() {
            if let id = view.identifier?.rawValue {
                result[id] = view.convert(view.bounds, to: host)
            }

            stack += view.subviews
        }

        return result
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
