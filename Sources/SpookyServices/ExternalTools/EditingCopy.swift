import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - EditingCopy

/// 交给编辑器的服务器文件副本：放在会话缓存里，记着最近一次与仓库所在机器一致的内容。
///
/// 副本读写、比对核对与写回更新均由 Rust 核心实现，本类型只作薄封装。
public final class EditingCopy: Sendable {
    /// 底层跨平台 Rust FFI 编辑器副本对象。
    package let ffi: FfiEditingCopy

    /// 原文件在仓库所在机器上的绝对路径。
    public var path: String { ffi.path() }

    /// 本机副本，交给编辑器打开。
    public var file: URL { URL(fileURLWithPath: ffi.filePath()) }

    /// 从 Rust FFI 编辑器副本对象构造服务模型。
    package init(ffi: FfiEditingCopy) {
        self.ffi = ffi
    }
}

// MARK: - Editing Copies

extension RepositoryFileCache {
    /// 把仓库所在机器上的文件取到缓存，作为交给编辑器的副本。
    ///
    /// - Parameter path: 文件在仓库所在机器上的路径；相对路径按工作区根目录解析，如 `.gitignore`。
    public func editingCopy(of path: String) async throws -> EditingCopy {
        let ffiCopy = try await withExternalToolFFI { ffiCache, token in
            try await ffiCache.editingCopy(path: path, cancelToken: token)
        }

        return EditingCopy(ffi: ffiCopy)
    }

    /// 编辑器保存后把副本写回原文件。
    ///
    /// 核对与写入在同一个仓库写锁里完成：原文件仍是最近一次一致的内容才写入；
    /// 原文件已在别处改过时抛出 ``ExternalToolError/fileChanged``，用户确认覆盖后以 `overwrite` 重试。
    ///
    /// - Parameters:
    ///   - copy: 编辑器打开的副本。
    ///   - overwrite: 原文件已在别处改过时仍然覆盖。
    /// - Returns: 是否写入了原文件；副本与原文件内容相同时不写入。
    @discardableResult
    public func writeBack(_ copy: EditingCopy, overwrite: Bool = false) async throws -> Bool {
        let ffiCopy = copy.ffi

        return try await withExternalToolFFI { ffiCache, token in
            try await ffiCache.writeBack(
                copy: ffiCopy,
                overwrite: overwrite,
                cancelToken: token
            )
        }
    }
}
