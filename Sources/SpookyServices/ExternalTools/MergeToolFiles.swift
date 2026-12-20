import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - MergeToolFiles

/// 交给外部合并工具的四个本机文件：共同祖先、我方、对方，以及工具写入结果的文件。
///
/// 准备逻辑与结果核对由 Rust 核心实现，工具退出后按结果文件的修改时间与内容判断是否产生了结果。
public struct MergeToolFiles: Sendable {
    /// 底层跨平台 Rust FFI 合并工具文件对象。
    package let ffi: FfiMergeToolFiles

    /// 冲突文件在仓库内的路径。
    public var path: String { ffi.path() }

    /// 共同祖先版本；两侧各自新增同名文件时是空文件。
    public var base: URL { URL(fileURLWithPath: ffi.basePath()) }

    /// 是否有共同祖先版本。
    public var hasBase: Bool { ffi.hasBase() }

    /// 我方版本。
    public var local: URL { URL(fileURLWithPath: ffi.localPath()) }

    /// 对方版本。
    public var remote: URL { URL(fileURLWithPath: ffi.remotePath()) }

    /// 工具写入合并结果的文件，与原文件同名。
    public var merged: URL { URL(fileURLWithPath: ffi.mergedPath()) }

    /// 从 Rust FFI 合并工具文件对象构造服务模型。
    package init(ffi: FfiMergeToolFiles) {
        self.ffi = ffi
    }

    /// 工具产生的合并结果：结果文件的修改时间晚于准备时，或内容与初值不同；都没有变化时为 nil。
    public func result() throws -> Data? {
        do {
            return try ffi.result()
        } catch {
            throw RustErrorMapping.mapExternalToolError(error)
        }
    }
}

// MARK: - Merge Tool

extension ExternalToolFiles {
    /// 为冲突文件准备合并工具的四个文件：三方版本经 Rust 核心并发读取取到本机缓存，结果文件写入工作区的当前内容。
    ///
    /// 只支持两侧都是普通文件的冲突；删除与修改的冲突没有可合并的两侧，抛出 ``ConflictResolutionError/versionUnavailable``。
    ///
    /// - Parameter entry: 冲突文件的状态条目，带有三方 stage 的对象哈希。
    public func prepareMerge(_ entry: StatusEntry) async throws -> MergeToolFiles {
        let ffiConflict = entry.conflict?.ffiValue

        let ffiFiles = try await cache.withExternalToolFFI { ffiCache, token in
            try await ffiExternalToolPrepareMerge(
                cache: ffiCache,
                path: entry.path,
                conflict: ffiConflict,
                cancelToken: token
            )
        }

        return MergeToolFiles(ffi: ffiFiles)
    }
}

// MARK: - Merge Result

extension WorkingCopyOperations {
    /// 把合并工具的结果写回工作区并标记解决：在 Rust 写锁内核对原文件未改动，按需留下备份，写入后 `git add`。
    ///
    /// - Parameters:
    ///   - result: 合并工具写出的内容。
    ///   - files: 准备合并工具时的文件，带有当时工作区里的内容。
    ///   - keepBackup: 是否把被覆盖的工作区文件留作 `<文件>.orig`。
    ///   - overwrite: 工作区文件已在别处改过时仍然覆盖；为 false 时抛出 ``ExternalToolError/fileChanged``。
    public func applyMergeResult(
        _ result: Data,
        for files: MergeToolFiles,
        keepBackup: Bool,
        overwrite: Bool = false
    ) async throws {
        try await runner.remote?.requireBundledWrapper()
        let ffiRunner = runner.ffi
        let ffiFiles = files.ffi

        do {
            try await withRustCancellation { token in
                try await ffiExternalToolApplyMergeResult(
                    runner: ffiRunner,
                    result: result,
                    files: ffiFiles,
                    keepBackup: keepBackup,
                    overwrite: overwrite,
                    cancelToken: token
                )
            }
        } catch {
            throw RustErrorMapping.mapExternalToolError(error)
        }
    }
}
