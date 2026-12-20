import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - Trash

extension RemoteConnection {
    /// 把 B 上的文件或目录移进 B 的废纸篓，使用连接体检找到的程序。
    ///
    /// - Parameters:
    ///   - paths: B 上的绝对路径。
    ///   - transaction: 当前持有的仓库写事务句柄。
    /// - Throws: B 上没有可用的废纸篓时抛出 ``RepositoryFileError/trashUnavailable``。
    package func moveToTrash(
        _ paths: [String],
        transaction: RepositoryWriteHandle? = nil
    ) async throws -> [TrashedItem] {
        let txID = transaction?.remoteTransactionID

        let items = try await performTrashTask { token in
            try await self.ffi.moveToTrash(
                paths: paths,

                // swiftformat:disable:next acronyms
                transactionId: txID,
                cancelToken: token
            )
        }

        return items.map(TrashedItem.init(ffi:))
    }

    /// 删除书签时把 B 上的仓库目录整个移进 B 的废纸篓；家目录、它的上级目录与卷或挂载点的顶层不移，目录已不存在时跳过。
    ///
    /// - Parameter path: B 上仓库目录的绝对路径。
    /// - Returns: 移走、跳过还是因为受保护没有移动。
    /// - Throws: B 上没有可用的废纸篓时抛出 ``RepositoryFileError/trashUnavailable``；连接与移动的失败照原样抛出。
    public func moveRepositoryToTrash(_ path: String) async throws -> RepositoryTrashResult {
        let result = try await performTrashTask { token in
            try await self.ffi.moveRepositoryToTrash(path: path, cancelToken: token)
        }

        return RepositoryTrashResult(ffi: result)
    }

    /// 把 B 的废纸篓里的项移回原处，缺少的上级目录一并建出；先核对全部，任何一项不满足时一项也不移动。
    ///
    /// - Parameters:
    ///   - moves: 每一项在废纸篓里的位置与原来的路径，都是 B 上的绝对路径。
    ///   - transaction: 当前持有的仓库写事务句柄。
    /// - Throws: 有的项已不在废纸篓里或原位置已被占用时抛出 ``RepositoryFileError/trashedItemsUnavailable``。
    package func putBack(
        _ moves: [(from: String, to: String)],
        transaction: RepositoryWriteHandle? = nil
    ) async throws {
        let pairs = moves.map { FfiKeyValue(key: $0.from, value: $0.to) }
        let txID = transaction?.remoteTransactionID

        try await performTrashTask { token in
            try await self.ffi.putBack(
                moves: pairs,

                // swiftformat:disable:next acronyms
                transactionId: txID,
                cancelToken: token
            )
        }
    }
}

// MARK: - Helpers

extension RemoteConnection {
    /// 统一包装底层远端废纸篓操作，负责包装器校验、协作取消传递与错误映射。
    private func performTrashTask<T: Sendable>(
        _ operation: @escaping @Sendable (FfiCancelToken) async throws -> T
    ) async throws -> T {
        try requireBundledWrapper()

        do {
            return try await withRustCancellation(operation)
        } catch {
            throw RustErrorMapping.mapRepositoryFileError(error)
        }
    }
}
