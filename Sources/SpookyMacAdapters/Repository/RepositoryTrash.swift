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
}
