import Foundation
import SpookyDomain

// MARK: - MacLocalTrashPort

/// macOS 平台本机废纸篓访问端口实现：经 `FileManager.trashItem` 移入系统废纸篓，并在原位还原时自动建出缺失上级目录。
public struct MacLocalTrashPort: LocalTrashPort {
    /// 创建 macOS 废纸篓端口实例。
    public init() { }

    /// 把本机文件或目录移进系统废纸篓，并返回包含废纸篓路径的转移记录。
    public func moveToTrash(_ paths: [String]) throws -> [TrashedItem] {
        guard !paths.isEmpty else {
            return []
        }

        return try paths.map { path in
            // trashItem 只接受 NSURL 的输出参数
            // swiftlint:disable:next legacy_objc_type
            var trashed: NSURL? = nil
            try FileManager.default.trashItem(at: URL(fileURLWithPath: path), resultingItemURL: &trashed)

            return TrashedItem(path: path, location: trashed?.path)
        }
    }

    /// 把废纸篓里的项移回原处，缺少的上级目录一并建出。
    ///
    /// 先核对每一项都还在废纸篓里、原位置空着，任何一项不满足时一项也不移动。
    public func putBack(_ items: [TrashedItem]) throws {
        let moves = items.compactMap { item in
            item.location.map { (from: $0, to: item.path) }
        }

        guard moves.count == items.count else {
            throw RepositoryFileError.trashedItemsUnavailable
        }

        guard !moves.isEmpty else {
            return
        }

        // 符号链接本身就是要移回的项，按链接自身判断是否存在
        let exists = { (path: String) in
            (try? FileManager.default.attributesOfItem(atPath: path)) != nil
        }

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
