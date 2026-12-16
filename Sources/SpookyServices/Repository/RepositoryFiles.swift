import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - RepositoryFiles

/// 工作区所在机器的文件访问边界：经 Rust FFI 统一处理本机文件系统与远端包装器流式读写。
public struct RepositoryFiles: Sendable {
    /// 一次读取随记录取回的内容的总字节数上限，超出的文件由大文件流式通道取回。
    package static let inlineReadBudget = 16 * 1024 * 1024

    /// 文件访问与 Git 使用相同的仓库和 SSH 会话。
    package let runner: GitRunner

    /// 建立文件访问服务，不立即访问磁盘或网络。
    public init(runner: GitRunner) {
        self.runner = runner
    }

    /// 批量读取已定位的绝对路径；缺失文件不进入快照，权限与传输失败仍抛错。
    public func read(_ paths: [String]) async throws -> [String: Data] {
        guard !paths.isEmpty else {
            return [:]
        }

        let entries = try await performFileTask { token in
            try await repositoryFilesRead(
                runner: runner.ffi,
                paths: paths,
                cancelToken: token
            )
        }

        return Dictionary(
            entries.map { ($0.path, $0.data) },
            uniquingKeysWith: { _, latest in latest }
        )
    }

    /// 批量读取已定位的绝对路径，连同文件在工作区所在机器上的修改时间；缺失文件不进入结果。
    ///
    /// 服务器上的修改时间精确到秒。
    public func readWithModificationDates(_ paths: [String]) async throws -> [String: (data: Data, modified: Date?)] {
        guard !paths.isEmpty else {
            return [:]
        }

        let entries = try await performFileTask { token in
            try await repositoryFilesReadWithDates(
                runner: runner.ffi,
                paths: paths,
                cancelToken: token
            )
        }

        return Dictionary(
            entries.map { entry in
                let modified = entry.modifiedUnixSecs.map { Date(timeIntervalSince1970: $0) }
                return (entry.path, (entry.data, modified))
            },
            uniquingKeysWith: { _, latest in latest }
        )
    }

    /// 写入文件；本机写入沿用原文件的权限。
    ///
    /// 服务器上先写进目标所在目录的临时文件，写完再改名替换，中途出错、断线或取消时原文件不变；
    /// 目标是符号链接时替换它最终指向的文件，已有文件的权限位照旧。
    public func write(_ data: Data, to path: String) async throws {
        try await performFileTask { token in
            try await repositoryFilesWrite(
                runner: runner.ffi,
                path: path,
                data: data,
                cancelToken: token
            )
        }
    }

    /// 把工作区所在机器上的文件复制到本机指定位置；文件不存在、没有权限时都抛出。
    ///
    /// - Parameters:
    ///   - path: 工作区所在机器上的绝对路径。
    ///   - destination: 本机目标文件，必须尚不存在。
    public func download(_ path: String, to destination: URL) async throws {
        try await performFileTask { token in
            try await repositoryFilesDownload(
                runner: runner.ffi,
                path: path,
                destinationPath: destination.path,
                cancelToken: token
            )
        }
    }

    /// 永久删除明确选中的文件，不递归进入嵌套仓库。
    package func remove(_ paths: [String]) async throws {
        guard !paths.isEmpty else {
            return
        }

        try await performFileTask { token in
            try await repositoryFilesRemove(
                runner: runner.ffi,
                paths: paths,
                cancelToken: token
            )
        }
    }

    /// 把工作区所在机器上的文件移到新位置，目标已存在时不覆盖。
    ///
    /// - Parameters:
    ///   - path: 原文件的绝对路径。
    ///   - destination: 目标的绝对路径，所在目录必须已存在。
    package func move(_ path: String, to destination: String) async throws {
        try await performFileTask { token in
            try await repositoryFilesMove(
                runner: runner.ffi,
                path: path,
                destination: destination,
                cancelToken: token
            )
        }
    }

    /// 确保目录存在：本机与服务器都逐级创建，已存在的各级目录不算失败。
    ///
    /// - Parameter path: 目录的绝对路径。
    package func createDirectory(_ path: String) async throws {
        try await performFileTask { token in
            try await repositoryFilesCreateDirectory(
                runner: runner.ffi,
                path: path,
                cancelToken: token
            )
        }
    }

    /// 删掉工作区所在机器上的一个目录及其全部内容，目录不存在时什么也不做。
    ///
    /// ``remove(_:)`` 只删文件，服务器经仓库连接在 B 上执行 `rm -rf`。
    ///
    /// - Parameter path: 目录的绝对路径。
    package func removeTree(_ path: String) async throws {
        try await performFileTask { token in
            try await repositoryFilesRemoveTree(
                runner: runner.ffi,
                path: path,
                cancelToken: token
            )
        }
    }

    /// 统一包装 Rust FFI 仓库文件任务，负责包装器校验、协作取消桥接与错误映射。
    package func performFileTask<T: Sendable>(
        _ operation: @escaping @Sendable (FfiCancelToken) async throws -> T
    ) async throws -> T {
        try await runner.remote?.requireBundledWrapper()

        do {
            return try await withRustCancellation(operation)
        } catch {
            throw RustErrorMapping.mapRepositoryFileError(error)
        }
    }
}
