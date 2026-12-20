import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - RepositoryFileCache

/// 交给本机程序打开的文件副本，Quick Look、默认程序与外部工具只拿到本机路径。
///
/// 全部缓存槽位分配、权限控制（0700）、远端下载与清理均由 Rust 核心实现，本类型只作薄桥接。
public final class RepositoryFileCache: Sendable {
    /// 底层跨平台 Rust FFI 文件缓存对象。
    package let ffi: FfiRepositoryFileCache

    /// 文件访问与 Git 使用相同的仓库和 SSH 会话；外部工具与编辑器副本经它读写仓库所在机器上的文件。
    package let runner: GitRunner

    /// 建立缓存，不立即访问磁盘或网络。
    ///
    /// - Parameters:
    ///   - runner: 目标仓库的共享执行器。
    ///   - baseDirectory: 宿主机提供的私有临时缓存父目录，默认使用系统临时目录。
    public init(
        runner: GitRunner,
        baseDirectory: URL = FileManager.default.temporaryDirectory
    ) {
        self.runner = runner
        ffi = FfiRepositoryFileCache(
            runner: runner.ffi,
            baseDirectory: baseDirectory.path
        )
    }

    /// 工作区文件的本机路径：本机仓库返回原文件，服务器仓库下载到缓存后返回副本。
    ///
    /// - Parameter path: 仓库内的相对路径。
    public func workingTreeFile(_ path: String) async throws -> URL {
        let localPath = try await withExternalToolFFI { cache, token in
            try await cache.workingTreeFile(path: path, cancelToken: token)
        }

        return URL(fileURLWithPath: localPath)
    }

    /// 把内容写成缓存中的同名文件，如某个版本的原文。
    ///
    /// - Parameters:
    ///   - data: 文件内容。
    ///   - name: 仓库内的路径或文件名，只取最后一段作为副本名。
    public func store(_ data: Data, named name: String) throws -> URL {
        do {
            let localPath = try ffi.store(data: data, named: name)
            return URL(fileURLWithPath: localPath)
        } catch {
            throw RustErrorMapping.mapExternalToolError(error)
        }
    }

    /// 新建一个空目录，供目录对比放入多个文件；目录名只取最后一段。
    ///
    /// - Parameter name: 目录名，如版本的短哈希。
    public func directory(named name: String) throws -> URL {
        do {
            let localPath = try ffi.directory(named: name)
            return URL(fileURLWithPath: localPath)
        } catch {
            throw RustErrorMapping.mapExternalToolError(error)
        }
    }

    /// 删除本缓存创建的全部副本；之后仍可继续使用，目录按需重建。
    public func removeAll() {
        ffi.removeAll()
    }

    /// 确认远端包装器就绪，经协作取消执行外部工具与缓存 FFI 调用，并统一转换服务层错误。
    package func withExternalToolFFI<T: Sendable>(
        _ operation: @escaping @Sendable (FfiRepositoryFileCache, FfiCancelToken) async throws -> T
    ) async throws -> T {
        try await runner.remote?.requireBundledWrapper()
        let cache = ffi

        do {
            return try await withRustCancellation { token in
                try await operation(cache, token)
            }
        } catch {
            throw RustErrorMapping.mapExternalToolError(error)
        }
    }
}
