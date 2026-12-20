import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - TrackedIndexEntries

/// 一组路径下已跟踪文件的索引项与 assume-unchanged 标记，撤销删除时据此原样恢复暂存区。
public struct TrackedIndexEntries: Sendable {
    /// `ls-files -s` 的记录：模式、对象、阶段与路径，可以原样交给 `update-index --index-info`。
    package let records: [String]

    /// 各记录的路径，与 ``records`` 一一对应。
    public let paths: [String]

    /// 其中标为 assume-unchanged 的路径。
    package let assumedUnchanged: [String]

    /// 转换为 Rust FFI 索引条目记录。
    package var ffiValue: FfiTrackedIndexEntries {
        FfiTrackedIndexEntries(
            records: records,
            paths: paths,
            assumedUnchanged: assumedUnchanged
        )
    }

    /// 从 Rust FFI 索引条目记录构造模型。
    package init(ffi entries: FfiTrackedIndexEntries) {
        records = entries.records
        paths = entries.paths
        assumedUnchanged = entries.assumedUnchanged
    }
}

// MARK: - FileDeletionError

/// 删除没有全部完成：已经移走的项留在废纸篓或已永久删除，其余的项没有动。
public struct FileDeletionError: Error, Sendable {
    /// 已从磁盘移走的项，仓库内的相对路径。
    public let removed: [String]

    /// 要删除的项都已移走，失败在之后把其中的已跟踪文件从索引移除时；为 false 时失败在移走这一步，删除都没有暂存。
    public let removedAll: Bool

    /// 中断删除的原始错误。
    public let underlying: any Error
}

// MARK: - Deletion

extension WorkingCopyOperations {
    /// 删除工作区里的文件与目录，其中已跟踪的文件同时从索引移除。
    ///
    /// - Parameters:
    ///   - paths: 仓库内的相对路径；以 `/` 结尾的是整个未跟踪或被忽略的目录。
    ///   - removal: 删除方式。
    /// - Returns: 移进废纸篓的各项；永久删除时为空。
    /// - Throws: 已移走一部分后失败或被取消时抛出 ``FileDeletionError``，一项都没移走时抛出原始错误。
    @discardableResult
    public func delete(
        _ paths: [String],
        removal: FileRemoval = .trash
    ) async throws -> [TrashedItem] {
        guard !paths.isEmpty else {
            return []
        }

        let ffiRemoval = removal.ffiValue

        let items = try await withWorkingCopyFFI { token in
            try await workingCopyDelete(
                runner: runner.ffi,
                paths: paths,
                removal: ffiRemoval,
                cancelToken: token
            )
        }

        return items.map(TrashedItem.init(ffi:))
    }

    /// 这些路径下已跟踪文件的索引项与 assume-unchanged 标记，路径按字面值匹配，目录展开成其中的文件。
    ///
    /// - Parameter paths: 仓库内的相对路径。
    public func trackedIndexEntries(under paths: [String]) async throws -> TrackedIndexEntries {
        let entries = try await withWorkingCopyFFI { token in
            try await workingCopyTrackedIndexEntries(
                runner: runner.ffi,
                paths: paths,
                cancelToken: token
            )
        }

        return TrackedIndexEntries(ffi: entries)
    }

    /// 撤销删除：核对仓库状态后把废纸篓里的项移回原处，并恢复索引项与 assume-unchanged 标记。
    public func restoreDeleted(
        _ trashed: [TrashedItem],
        entries: TrackedIndexEntries,
        contents: String? = nil
    ) async throws {
        let ffiTrashed = trashed.map(\.ffiValue)
        let ffiEntries = entries.ffiValue

        try await withWorkingCopyFFI { token in
            try await workingCopyRestoreDeleted(
                runner: runner.ffi,
                trashed: ffiTrashed,
                entries: ffiEntries,
                contents: contents,
                cancelToken: token
            )
        }
    }
}

// MARK: - FileRemoval + FFI

extension FileRemoval {
    /// 转换为 Rust FFI 文件删除方式枚举。
    package var ffiValue: FfiFileRemoval {
        switch self {
        case .trash:
            .trash

        case .permanent:
            .permanent
        }
    }
}
