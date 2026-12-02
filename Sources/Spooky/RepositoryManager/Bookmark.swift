import Foundation
import SpookyDomain

// MARK: - Bookmark + LocalFileSystem

extension Bookmark {
    /// 本机仓库的目录已不在磁盘上；服务器仓库与文件夹都不算。
    var isLocalDirectoryGone: Bool {
        isLocalDirectoryGone(fileExists: FileManager.default.fileExists(atPath:))
    }
}
