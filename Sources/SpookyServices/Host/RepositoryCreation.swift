import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - RepositoryCreation

/// 新建仓库：经 Rust 核心在本机或服务器上执行 `git init`。
public enum RepositoryCreation {
    /// 在目标路径新建空仓库；目录不存在时一并创建，已是目录时在其中初始化。
    ///
    /// 服务器上不带 `-C`，路径作为参数交给 B 上的 Git，模板用 B 上 Git 自己的；初始分支名由 `init.defaultBranch` 决定。
    ///
    /// - Parameter location: 本机或服务器上的目标路径，必须是绝对路径。
    /// - Returns: 新仓库的位置，可直接用来打开。
    /// - Throws: 路径不是绝对路径或已存在且不是目录时抛出 ``HostOperationError``，Git 失败时抛出 ``GitError``。
    @discardableResult
    public static func initialize(
        _ location: RepositoryLocation,
        transport: TransportRuntime = TransportRuntime()
    ) async throws -> RepositoryLocation {
        try await initialize(location, transport: transport) { GitRunner(location: $0, transport: transport) }
    }

    /// 与公开的 ``initialize(_:transport:)`` 相同，本机经指定方式创建执行器，测试据此隔离用户的 Git 配置。
    @discardableResult
    package static func initialize(
        _ location: RepositoryLocation,
        transport: TransportRuntime = TransportRuntime(),
        localRunner: (RepositoryLocation) -> GitRunner
    ) async throws -> RepositoryLocation {
        do {
            if let host = location.host {
                let connection = transport.host(host)
                try await connection.requireBundledWrapper()
                let ffiConnection = connection.ffi

                let canonical = try await withRustCancellation { token in
                    try await hostInitializeRemote(
                        connection: ffiConnection,
                        path: location.path,
                        cancelToken: token
                    )
                }

                return .remote(host: host, path: canonical)
            }

            let runner = localRunner(.local(path: location.path))
            let ffiRunner = runner.ffi

            let canonical = try await withRustCancellation { token in
                try await hostInitializeLocal(
                    runner: ffiRunner,
                    path: location.path,
                    cancelToken: token
                )
            }

            return .local(path: canonical)
        } catch {
            throw RustErrorMapping.mapHostOperationError(error)
        }
    }
}
