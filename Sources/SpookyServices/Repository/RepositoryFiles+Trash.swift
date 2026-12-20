import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - Trash

extension RepositoryFiles {
    /// 把文件或目录移进工作区所在机器的废纸篓，并记进当前写操作的 ``TrashLog``。
    ///
    /// - Parameter paths: 绝对路径；目录连同其中的内容一起移进废纸篓。
    /// - Returns: 各项在废纸篓里的位置，与 `paths` 一一对应。
    /// - Throws: 服务器或本机没有可用的废纸篓时抛出 ``RepositoryFileError/trashUnavailable``。
    @discardableResult
    package func moveToTrash(_ paths: [String]) async throws -> [TrashedItem] {
        guard !paths.isEmpty else {
            return []
        }

        let items = try await performFileTask { token in
            try await repositoryFilesMoveToTrash(
                runner: runner.ffi,
                paths: paths,
                cancelToken: token
            )
        }

        return items.map(TrashedItem.init(ffi:))
    }

    /// 把废纸篓里的项移回原处，缺少的上级目录一并建出。
    ///
    /// 先核对每一项都还在废纸篓里、原位置空着，任何一项不满足时一项也不移动。
    ///
    /// - Throws: 有的项位置不明、已不在废纸篓里或原位置已被占用时抛出 ``RepositoryFileError/trashedItemsUnavailable``。
    package func putBack(_ items: [TrashedItem]) async throws {
        guard !items.isEmpty else {
            return
        }

        let ffiItems = items.map(\.ffiValue)

        try await performFileTask { token in
            try await repositoryFilesPutBack(
                runner: runner.ffi,
                items: ffiItems,
                cancelToken: token
            )
        }
    }
}
