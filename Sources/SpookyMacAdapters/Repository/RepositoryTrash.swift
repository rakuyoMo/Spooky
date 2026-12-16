import Foundation
import SpookyDomain

// MARK: - Trash

extension RepositoryFiles {
    /// 从本机 Git 元数据的已定位路径中筛出存在的目录，目录内容保持在文件系统上。
    func existingLocalDirectories(_ paths: [String]) -> [String] {
        guard runner.remote == nil else {
            return []
        }

        return paths.filter {
            var directory: ObjCBool = false
            return FileManager.default.fileExists(atPath: $0, isDirectory: &directory) && directory.boolValue
        }
    }

    /// 把文件或目录移进工作区所在机器的废纸篓，并记进当前写操作的 ``TrashLog``。
    ///
    /// 服务器上使用连接体检找到的程序，远端路径只作为参数交给 B 上的程序。
    ///
    /// - Parameter paths: 绝对路径；目录连同其中的内容一起移进废纸篓。
    /// - Returns: 各项在废纸篓里的位置，与 `paths` 一一对应。
    /// - Throws: 服务器没有可用的废纸篓时抛出 ``RepositoryFileError/trashUnavailable``。
    @discardableResult
    func moveToTrash(_ paths: [String]) async throws -> [TrashedItem] {
        guard !paths.isEmpty else { return [] }

        let items: [TrashedItem] =
            if let remote = runner.remote {
                try await remote.moveToTrash(paths, transaction: runner.transaction)
            } else {
                try paths.map { path in
                    // trashItem 只接受 NSURL 的输出参数
                    // swiftlint:disable:next legacy_objc_type
                    var trashed: NSURL? = nil
                    try FileManager.default.trashItem(at: URL(fileURLWithPath: path), resultingItemURL: &trashed)

                    return TrashedItem(path: path, location: trashed?.path)
                }
            }

        runner.trashLog?.append(items)
        return items
    }

    /// 把废纸篓里的项移回原处，缺少的上级目录一并建出。
    ///
    /// 先核对每一项都还在废纸篓里、原位置空着，任何一项不满足时一项也不移动。
    ///
    /// - Throws: 有的项位置不明、已不在废纸篓里或原位置已被占用时抛出 ``RepositoryFileError/trashedItemsUnavailable``。
    func putBack(_ items: [TrashedItem]) async throws {
        let moves = items.compactMap { item in item.location.map { (from: $0, to: item.path) } }

        guard moves.count == items.count else {
            throw RepositoryFileError.trashedItemsUnavailable
        }

        guard !moves.isEmpty else { return }

        if let remote = runner.remote {
            try await remote.putBack(moves, transaction: runner.transaction)
            return
        }

        // 符号链接本身就是要移回的项，按链接自身判断是否存在
        let exists = { (path: String) in (try? FileManager.default.attributesOfItem(atPath: path)) != nil }

        guard moves.allSatisfy({ exists($0.from) && !exists($0.to) }) else {
            throw RepositoryFileError.trashedItemsUnavailable
        }

        for move in moves {
            let destination = URL(fileURLWithPath: move.to)

            try FileManager.default.createDirectory(
                at: destination.deletingLastPathComponent(),
                withIntermediateDirectories: true
            )
            try FileManager.default.moveItem(at: URL(fileURLWithPath: move.from), to: destination)
        }
    }
}
