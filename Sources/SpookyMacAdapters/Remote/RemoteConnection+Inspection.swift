import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - Inspection

extension RemoteConnection {
    /// 一次往返检查多个远端路径是否存在，状态文件读取据此跳过不存在的文件。
    func inspect(_ paths: [String]) async throws -> [Bool] {
        try requireBundledWrapper()

        do {
            return try await withRustCancellation { token in
                try await self.ffi.inspectPaths(paths: paths, cancelToken: token)
            }
        } catch {
            throw Self.mapOperationError(error)
        }
    }
}
