import Foundation
import SpookyDomain

// MARK: - BookmarkEngineEvent

/// 无头书签存储的增量变化事件。
public enum BookmarkEngineEvent: Sendable, Equatable {
    /// 书签树、最近清空时间或失效标记已更新。
    case updated(count: Int, missingCount: Int)
}

// MARK: - BookmarkEngine

/// 跨窗口共享的无头仓库书签引擎：管理本机与服务器仓库书签树、文件夹、最近打开时间与失效标记，
/// 通过 `PersistencePort` 持久化，不依赖 `Observation` 或平台 UI 框架。
@MainActor
public final class BookmarkEngine {
    /// 书签树在持久化存储里的键。
    public static let key = "repositoryBookmarks"

    /// 最近一次清空最近打开列表的时间在持久化存储里的键。
    public static let recentsClearedKey = "recentlyOpenedClearedDate"

    /// 旧版本最近记录的键：位置列表，最近使用的在前。
    private static let legacyKey = "recentRepositories"

    /// 更早版本最近记录的键：本机路径列表。
    private static let legacyPathsKey = "recentRepositoryPaths"

    /// 存储只有名称、位置、顺序与打开时间，不含仓库内容或凭据。
    public let persistence: any PersistencePort

    /// 最外层的书签，按手动顺序排列。
    public private(set) var items: [Bookmark]

    /// 最近一次清空最近打开列表的时间。
    public private(set) var recentsCleared: Date? = nil

    /// 最近一次检查或打开失败的仓库位置。
    public private(set) var missing: Set<RepositoryLocation> = []

    /// 最近一次选中或打开时认出目录已不存在的服务器仓库，是 `missing` 的子集。
    public private(set) var directoryGone: Set<RepositoryLocation> = []

    /// 状态变更回调，供 `@Observable` UI 桥接层同步。
    public var onChange: (@MainActor (BookmarkEngineEvent) -> Void)? = nil

    /// 异步事件流续体表。
    private var streamContinuations: [UUID: AsyncStream<BookmarkEngineEvent>.Continuation] = [:]

    /// 按树的先序排列的全部仓库书签。
    public var repositories: [Bookmark] { items.repositories }

    /// 上次清空最近打开列表之后打开过的仓库书签，最近打开的在前。
    public var recentlyOpened: [Bookmark] {
        repositories
            .filter { ($0.lastOpened ?? .distantPast) > (recentsCleared ?? .distantPast) }
            .sorted { ($0.lastOpened ?? .distantPast) > ($1.lastOpened ?? .distantPast) }
    }

    /// 读取保存的书签；还没有书签时迁移旧版本的最近记录，不连接服务器也不删除失效记录。
    ///
    /// - Parameter persistence: 持久化端口。
    public init(persistence: any PersistencePort) {
        self.persistence = persistence
        recentsCleared = persistence.date(forKey: Self.recentsClearedKey)

        if let data = persistence.data(forKey: Self.key) {
            items = (try? JSONDecoder().decode([Bookmark].self, from: data)) ?? []
            return
        }

        items = Self.legacyLocations(in: persistence).map(Bookmark.repository)

        // 没有旧记录时等第一次修改再写入
        let hasLegacyData = persistence.data(forKey: Self.legacyKey) != nil
        let hasLegacyPaths = persistence.stringArray(forKey: Self.legacyPathsKey) != nil

        guard hasLegacyData || hasLegacyPaths else {
            return
        }

        // 迁移结果立即写入新键，旧键随之删除，之后不再重复迁移
        save()
        persistence.removeObject(forKey: Self.legacyKey)
        persistence.removeObject(forKey: Self.legacyPathsKey)
    }

    /// 订阅书签变更事件流。
    public func events() -> AsyncStream<BookmarkEngineEvent> {
        let id = UUID()
        let (stream, continuation) = AsyncStream<BookmarkEngineEvent>.makeStream()
        streamContinuations[id] = continuation
        continuation.onTermination = { [weak self] _ in
            Task { @MainActor [weak self] in
                self?.streamContinuations.removeValue(forKey: id)
            }
        }
        return stream
    }

    /// 找到指定的书签。
    public func bookmark(_ id: Bookmark.ID) -> Bookmark? {
        items.bookmark(id)
    }

    /// 指向某个仓库位置的书签。
    public func bookmark(for location: RepositoryLocation) -> Bookmark? {
        repositories.first { $0.location == location }
    }

    /// 书签所在的文件夹；在最外层或找不到时为 nil。
    public func parent(of id: Bookmark.ID) -> Bookmark.ID? {
        items.parent(of: id) ?? nil
    }

    /// 仓库是否已失效。
    public func isMissing(_ location: RepositoryLocation) -> Bool {
        missing.contains(location)
    }

    /// 服务器上是否已没有这个仓库的目录。
    public func isDirectoryGone(_ location: RepositoryLocation) -> Bool {
        directoryGone.contains(location)
    }

    /// 清空最近打开列表：记下清空时间并写入存储，书签与打开时间保留。
    public func clearRecentlyOpened(at date: Date = Date()) {
        recentsCleared = date
        persistence.set(date, forKey: Self.recentsClearedKey)
        notify()
    }

    /// 标记打开或检查失败的仓库，书签仍保留供重试。
    public func markMissing(_ location: RepositoryLocation, directoryGone isGone: Bool = false) {
        guard bookmark(for: location) != nil else {
            return
        }

        missing.insert(location)

        if isGone {
            directoryGone.insert(location)
        } else {
            directoryGone.remove(location)
        }

        notify()
    }

    /// 仓库重新可用时去掉失效标记。
    public func markAvailable(_ location: RepositoryLocation) {
        missing.remove(location)
        directoryGone.remove(location)
        notify()
    }

    /// 加入一个仓库书签；同一位置已有书签时不重复加入，返回已有的标识。
    @discardableResult
    public func add(_ location: RepositoryLocation, into folder: Bookmark.ID? = nil, at index: Int? = nil) -> Bookmark.ID {
        if let existing = bookmark(for: location) {
            return existing.id
        }

        let bookmark = Bookmark.repository(location)
        insert([bookmark], into: folder, at: index)
        return bookmark.id
    }

    /// 新建文件夹并返回标识。
    @discardableResult
    public func addFolder(named name: String, into folder: Bookmark.ID? = nil, at index: Int? = nil) -> Bookmark.ID {
        let bookmark = Bookmark.folder(named: name)
        insert([bookmark], into: folder, at: index)
        return bookmark.id
    }

    /// 记下仓库在窗口中打开的时间并去掉失效标记；尚无书签的仓库追加到最外层末尾。
    public func recordOpened(_ location: RepositoryLocation, at date: Date = Date()) {
        let id = add(location)
        change { $0.update(id) { $0.lastOpened = date } }
        markAvailable(location)
    }

    /// 书签位置经确认重定向到新位置时更新书签；目标已有书签时不改动。
    public func relocate(_ location: RepositoryLocation, to canonical: RepositoryLocation) {
        guard
            location != canonical,
            bookmark(for: canonical) == nil,
            let original = bookmark(for: location)
        else {
            return
        }

        let defaultName = Bookmark.repository(location).name

        change { items in
            items.update(original.id) {
                $0.location = canonical

                // 用户未改过的默认名称随新位置更新
                if $0.name == defaultName {
                    $0.name = Bookmark.repository(canonical).name
                }
            }
        }
    }

    /// 改名；去掉首尾空白后为空的名字不接受。
    public func rename(_ id: Bookmark.ID, to name: String) {
        let trimmed = name.trimmingCharacters(in: .whitespacesAndNewlines)

        guard !trimmed.isEmpty else {
            return
        }

        change { $0.update(id) { $0.name = trimmed } }
    }

    /// 能否把这些书签移进目标文件夹：目标须为现有文件夹，且文件夹不能移进自身或子文件夹。
    public func canMove(_ ids: [Bookmark.ID], into folder: Bookmark.ID?) -> Bool {
        guard let folder else {
            return true
        }

        guard items.bookmark(folder)?.isFolder ?? false else {
            return false
        }

        return !ids.contains { $0 == folder || items.isInside(folder, folder: $0) }
    }

    /// 移动书签并保持原有先后顺序。
    public func move(_ ids: [Bookmark.ID], into folder: Bookmark.ID?, at index: Int?) {
        guard canMove(ids, into: folder) else {
            return
        }

        let moving = Set(ids)
        let siblings = items.children(of: folder)
        let target = min(index ?? siblings.count, siblings.count)

        // 插入位置前面被移走的同级书签要扣掉，否则会往后错位
        let shift = siblings.prefix(target).filter { moving.contains($0.id) }.count

        change { items in
            let removed = items.remove(moving)

            items.updateChildren(of: folder) {
                $0.insert(contentsOf: removed, at: target - shift)
            }
        }
    }

    /// 删除书签；文件夹连同子项一并删除。
    public func delete(_ ids: [Bookmark.ID]) {
        change { _ = $0.remove(Set(ids)) }
    }

    /// 文件夹的子项按显示名排序，不进入下一层；nil 表示最外层。
    public func sortChildren(of folder: Bookmark.ID?) {
        change { items in
            items.updateChildren(of: folder) {
                $0.sort { $0.displayName.localizedStandardCompare($1.displayName) == .orderedAscending }
            }
        }
    }

    /// 显式关闭并结束所有事件流。
    public func close() {
        for continuation in streamContinuations.values {
            continuation.finish()
        }

        streamContinuations.removeAll()
    }
}

// MARK: - Private

extension BookmarkEngine {
    /// 读取旧版本的最近仓库记录。
    private static func legacyLocations(in persistence: any PersistencePort) -> [RepositoryLocation] {
        if
            let data = persistence.data(forKey: legacyKey),
            let saved = try? JSONDecoder().decode([RepositoryLocation].self, from: data)
        {
            return saved
        }

        return (persistence.stringArray(forKey: legacyPathsKey) ?? []).map { .local(path: $0) }
    }

    /// 插入书签到目标文件夹的指定位置，文件夹不存在时落到最外层末尾。
    private func insert(_ bookmarks: [Bookmark], into folder: Bookmark.ID?, at index: Int?) {
        let destination = folder.flatMap { (items.bookmark($0)?.isFolder ?? false) ? $0 : nil }
        let position = destination == folder ? index : nil

        change { items in
            items.updateChildren(of: destination) {
                $0.insert(contentsOf: bookmarks, at: min(position ?? $0.count, $0.count))
            }
        }
    }

    /// 整树写回持久化端口。
    private func save() {
        if let data = try? JSONEncoder().encode(items) {
            persistence.set(data, forKey: Self.key)
        }
    }

    /// 改写书签树、写回存储并清理已删除仓库的失效标记。
    private func change(_ edit: (inout [Bookmark]) -> Void) {
        edit(&items)
        save()

        let locations = Set(repositories.compactMap(\.location))
        missing.formIntersection(locations)
        directoryGone.formIntersection(locations)
        notify()
    }

    /// 广播书签变化事件。
    private func notify() {
        let event = BookmarkEngineEvent.updated(count: items.count, missingCount: missing.count)
        onChange?(event)

        for continuation in streamContinuations.values {
            continuation.yield(event)
        }
    }
}
