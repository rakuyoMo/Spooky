import Foundation

// MARK: - Bookmark

/// 仓库管理里的一项书签：一个本机或服务器仓库，或者一个装着其它书签的文件夹。
public struct Bookmark: Codable, Hashable, Identifiable, Sendable {
    /// 书签的身份，改名与移动后不变。
    public let id: UUID

    /// 用户可以改的名称；服务器仓库显示时另加主机前缀。
    public var name: String

    /// 仓库位置；文件夹没有位置。
    public var location: RepositoryLocation?

    /// 文件夹里的书签，按手动调整的顺序排列；仓库没有子项。
    public var children: [Self] = []

    /// 最近一次在窗口中打开的时间；文件夹与没有打开过的仓库没有。
    public var lastOpened: Date?

    /// 是否是文件夹。
    public var isFolder: Bool { location == nil }

    /// 列表、详情与菜单显示的名称：服务器仓库带主机前缀，避免与本机同名仓库混淆。
    public var displayName: String { (location?.host.map { $0 + ":" } ?? "") + name }

    /// 列表与详情头部的系统符号：文件夹与本机仓库是文件夹轮廓，服务器仓库是机架。
    public var symbolName: String {
        location?.host == nil ? "folder" : "server.rack"
    }

    /// 创建书签项。
    public init(
        id: UUID = UUID(),
        name: String,
        location: RepositoryLocation? = nil,
        children: [Self] = [],
        lastOpened: Date? = nil
    ) {
        self.id = id
        self.name = name
        self.location = location
        self.children = children
        self.lastOpened = lastOpened
    }

    /// 一个仓库书签，名称默认取工作区的目录名。
    public static func repository(_ location: RepositoryLocation) -> Self {
        let leaf = location.host == nil ? LocalPath(location.path).name : RemotePosixPath(location.path).name
        return Self(id: UUID(), name: leaf, location: location)
    }

    /// 一个空文件夹。
    public static func folder(named name: String) -> Self {
        Self(id: UUID(), name: name)
    }

    /// 判断本机仓库目录是否已不存在，由宿主传入文件存在性检查以保持领域层纯值语义。
    ///
    /// - Parameter fileExists: 检查本机路径是否存在的函数。
    public func isLocalDirectoryGone(fileExists: (String) -> Bool) -> Bool {
        guard let location, location.host == nil else {
            return false
        }

        return !fileExists(location.path)
    }
}

// MARK: - Tree

extension [Bookmark] {
    /// 按树的先序排列的全部仓库书签。
    public var repositories: [Bookmark] {
        flatMap { $0.isFolder ? $0.children.repositories : [$0] }
    }

    /// 按树的先序排列的全部书签，文件夹与仓库都算。
    public var flattened: [Bookmark] {
        flatMap { [$0] + $0.children.flattened }
    }

    /// 找到指定的书签，文件夹里的也算。
    public func bookmark(_ id: Bookmark.ID) -> Bookmark? {
        for item in self {
            if item.id == id {
                return item
            }

            if let found = item.children.bookmark(id) {
                return found
            }
        }

        return nil
    }

    /// 书签所在的文件夹：外层为 nil 的结果表示没有这个书签，内层为 nil 表示它在最外层。
    public func parent(of id: Bookmark.ID, in folder: Bookmark.ID? = nil) -> Bookmark.ID?? {
        for item in self {
            if item.id == id {
                return .some(folder)
            }

            if let found = item.children.parent(of: id, in: item.id) {
                return found
            }
        }

        return nil
    }

    /// 一个文件夹的子项；nil 表示最外层。
    public func children(of folder: Bookmark.ID?) -> [Bookmark] {
        guard let folder else {
            return self
        }

        return bookmark(folder)?.children ?? []
    }

    /// `id` 是否在文件夹 `folder` 里面，不论隔着几层。
    public func isInside(_ id: Bookmark.ID, folder: Bookmark.ID) -> Bool {
        bookmark(folder)?.children.bookmark(id) != nil
    }

    /// 只改一个书签；找不到时什么也不做。
    public mutating func update(_ id: Bookmark.ID, _ change: (inout Bookmark) -> Void) {
        for index in indices {
            if self[index].id == id {
                change(&self[index])
                return
            }

            self[index].children.update(id, change)
        }
    }

    /// 改一个文件夹的子项列表；nil 表示最外层。
    public mutating func updateChildren(of folder: Bookmark.ID?, _ change: (inout [Bookmark]) -> Void) {
        guard let folder else {
            change(&self)
            return
        }

        update(folder) { change(&$0.children) }
    }

    /// 移除指定的书签并按树的先序返回它们；文件夹连同里面的书签一起移除，里面被单独选中的不再重复返回。
    public mutating func remove(_ ids: Set<Bookmark.ID>) -> [Bookmark] {
        var removed: [Bookmark] = []
        var kept: [Bookmark] = []

        for var item in self {
            if ids.contains(item.id) {
                removed.append(item)
                continue
            }

            // 没被选中的文件夹继续往里找，它自己留在原处
            removed += item.children.remove(ids)
            kept.append(item)
        }

        self = kept
        return removed
    }
}
