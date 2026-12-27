import Foundation
import SpookyDomain

// MARK: - Adding

extension RepositoryBookmarks {
    /// 加入一个仓库书签；同一位置已有书签时不重复加入，返回已有的那个；持久化或目标异常时抛出 ``BookmarkMutationError``。
    ///
    /// - Parameters:
    ///   - location: 已验证的仓库位置。
    ///   - folder: 放进的文件夹；nil 表示最外层。
    ///   - index: 在文件夹里的位置；nil 表示放到最后。
    /// - Returns: 新书签或已有书签的身份。
    @discardableResult
    func add(_ location: RepositoryLocation, into folder: Bookmark.ID? = nil, at index: Int? = nil) throws -> Bookmark.ID {
        try performEditing {
            try core.add(location, into: folder, at: index).id
        }
    }

    /// 新建文件夹并返回它的身份；持久化或目标异常时抛出 ``BookmarkMutationError``。
    ///
    /// - Parameters:
    ///   - name: 文件夹名。
    ///   - folder: 所在的文件夹；nil 表示最外层。
    ///   - index: 在文件夹里的位置；nil 表示放到最后。
    @discardableResult
    func addFolder(named name: String, into folder: Bookmark.ID? = nil, at index: Int? = nil) throws -> Bookmark.ID {
        try performEditing {
            try core.addFolder(named: name, into: folder, at: index).id
        }
    }

    /// 记下仓库在窗口中打开的时间并去掉失效标记；还没有书签的仓库加到最外层的最后。
    ///
    /// - Parameters:
    ///   - location: Git 确认后的仓库位置。
    ///   - date: 打开的时间。
    func recordOpened(_ location: RepositoryLocation, at date: Date = Date()) throws {
        try performEditing {
            try core.recordOpened(location, at: date)
        }
    }

    /// 书签里的位置经 Git 确认是另一个位置时（子目录、符号链接），书签改指向确认后的位置。
    ///
    /// 确认后的位置已有自己的书签时不改动。
    ///
    /// - Parameters:
    ///   - location: 书签原来的位置。
    ///   - canonical: Git 确认后的工作区位置。
    func relocate(_ location: RepositoryLocation, to canonical: RepositoryLocation) throws {
        try performEditing {
            try core.relocate(location, to: canonical)
        }
    }
}

// MARK: - Editing

extension RepositoryBookmarks {
    /// 改名；去掉首尾空白后为空的名字不接受。
    func rename(_ id: Bookmark.ID, to name: String) throws {
        try performEditing {
            try core.rename(id, to: name)
        }
    }

    /// 能否把这些书签移进指定的文件夹：目标必须是现有的文件夹，文件夹不能移进它自己或它里面的文件夹。
    func canMove(_ ids: [Bookmark.ID], into folder: Bookmark.ID?) -> Bool {
        core.canMove(ids, into: folder)
    }

    /// 移动书签，保持它们原来的先后顺序。
    ///
    /// - Parameters:
    ///   - ids: 要移动的书签；文件夹里同时被选中的书签随文件夹一起移动。
    ///   - folder: 目标文件夹；nil 表示最外层。
    ///   - index: 移动前目标文件夹里的插入位置；nil 表示放到最后。
    func move(_ ids: [Bookmark.ID], into folder: Bookmark.ID?, at index: Int?) throws {
        try performEditing {
            try core.move(ids, into: folder, at: index)
        }
    }

    /// 删除书签；文件夹连同里面的书签一起删除。只移除记录，不动磁盘或服务器上的仓库。
    func delete(_ ids: [Bookmark.ID]) throws {
        try performEditing {
            try core.delete(ids)
        }
    }

    /// 文件夹的子项按显示名排序，不进入下一层；nil 表示最外层。
    func sortChildren(of folder: Bookmark.ID?) throws {
        try performEditing {
            try core.sortChildren(of: folder)
        }
    }

    /// 执行书签树变更；遇到已上报给界面的离线并发冲突时，通过 `reload()` 消费旧冲突队列并同步最新磁盘快照后再原样抛出。
    private func performEditing<T>(_ work: () throws -> T) throws -> T {
        do {
            return try work()
        } catch BookmarkMutationError.conflict {
            reload()
            throw BookmarkMutationError.conflict
        }
    }
}
