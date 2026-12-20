import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - HostDirectoryEntry

/// 目录浏览里的一个子目录。
public struct HostDirectoryEntry: Sendable, Hashable {
    /// 目录名。
    public let name: String

    /// 绝对路径。
    public let path: String

    /// 登录用户能否打开并列出这个目录。
    public let isReadable: Bool

    /// 目录里有 `.git`（目录或文件），即已是 Git 工作区。
    public let isRepository: Bool

    /// 创建子目录条目。
    public init(name: String, path: String, isReadable: Bool, isRepository: Bool) {
        self.name = name
        self.path = path
        self.isReadable = isReadable
        self.isRepository = isRepository
    }

    /// 从 Rust FFI 子目录条目构造领域服务模型。
    package init(ffi entry: FfiHostDirectoryEntry) {
        self.init(
            name: entry.name,
            path: entry.path,
            isReadable: entry.isReadable,
            isRepository: entry.isRepository
        )
    }
}

// MARK: - HostPathStatus

/// 目标路径在所在机器上的情况，新建与克隆前据此判断能否使用。
public struct HostPathStatus: Sendable, Equatable {
    /// 路径存在；符号链接按它指向的目标判断。
    public let exists: Bool

    /// 路径是目录。
    public let isDirectory: Bool

    /// 目录能打开列出，文件能读取。
    public let isReadable: Bool

    /// 登录用户能在这里写入。
    public let isWritable: Bool

    /// 是目录，且除 “.” 与 “..” 外没有任何条目。
    public let isEmpty: Bool

    /// 目录里有 `.git`，即已是 Git 工作区。
    public let isRepository: Bool

    /// 创建目标路径状态快照。
    public init(
        exists: Bool,
        isDirectory: Bool,
        isReadable: Bool,
        isWritable: Bool,
        isEmpty: Bool,
        isRepository: Bool
    ) {
        self.exists = exists
        self.isDirectory = isDirectory
        self.isReadable = isReadable
        self.isWritable = isWritable
        self.isEmpty = isEmpty
        self.isRepository = isRepository
    }

    /// 从 Rust FFI 路径状态快照构造领域服务模型。
    package init(ffi status: FfiHostPathStatus) {
        self.init(
            exists: status.exists,
            isDirectory: status.isDirectory,
            isReadable: status.isReadable,
            isWritable: status.isWritable,
            isEmpty: status.isEmpty,
            isRepository: status.isRepository
        )
    }
}

// MARK: - HostDirectories

/// 仓库还不存在时浏览与检查目标机器上的目录；本机使用 Rust 原生文件系统遍历，服务器经主机连接在 B 上执行。
public enum HostDirectories {
    /// 列出目录里的子目录，按名称的本地化标准顺序排序；文件与 “.”、“..” 不列出，隐藏目录照常列出。
    ///
    /// - Parameter directory: 本机或服务器上的目录，路径必须是绝对路径。
    /// - Throws: 目录不存在、不是目录或不能读取时抛出 ``HostOperationError``。
    public static func list(
        _ directory: RepositoryLocation,
        transport: TransportRuntime = TransportRuntime()
    ) async throws -> [HostDirectoryEntry] {
        let entries: [FfiHostDirectoryEntry]

        do {
            if let host = directory.host {
                let connection = transport.host(host)
                try await connection.requireBundledWrapper()
                let ffiConnection = connection.ffi

                entries = try await withRustCancellation { token in
                    try await hostListRemote(
                        connection: ffiConnection,
                        path: directory.path,
                        cancelToken: token
                    )
                }
            } else {
                entries = try await withRustCancellation { token in
                    try await hostListLocal(
                        path: directory.path,
                        cancelToken: token
                    )
                }
            }
        } catch {
            throw RustErrorMapping.mapHostOperationError(error)
        }

        // 在 Swift 侧沿用 macOS 的本地化标准排序，确保文件名数字与区域顺序一致。
        return entries
            .map(HostDirectoryEntry.init(ffi:))
            .sorted { $0.name.localizedStandardCompare($1.name) == .orderedAscending }
    }

    /// 检查路径的存在性与权限，不存在不算错误。
    ///
    /// - Parameter location: 本机或服务器上的路径，必须是绝对路径。
    public static func status(
        of location: RepositoryLocation,
        transport: TransportRuntime = TransportRuntime()
    ) async throws -> HostPathStatus {
        do {
            let status: FfiHostPathStatus

            if let host = location.host {
                let connection = transport.host(host)
                try await connection.requireBundledWrapper()
                let ffiConnection = connection.ffi

                status = try await withRustCancellation { token in
                    try await hostStatusRemote(
                        connection: ffiConnection,
                        path: location.path,
                        cancelToken: token
                    )
                }
            } else {
                status = try await withRustCancellation { token in
                    try await hostStatusLocal(
                        path: location.path,
                        cancelToken: token
                    )
                }
            }

            return HostPathStatus(ffi: status)
        } catch {
            throw RustErrorMapping.mapHostOperationError(error)
        }
    }
}
