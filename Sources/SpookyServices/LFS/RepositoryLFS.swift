import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - LFSStatus

/// 仓库所在机器上 Git LFS 的情况。
public struct LFSStatus: Sendable, Equatable {
    /// `git lfs version` 输出的第一行，如 `git-lfs/3.4.0 (GitHub; darwin arm64; go 1.21)`；找不到 Git LFS 时为 nil。
    public let version: String?

    /// 仓库启用了 Git LFS，判断见 ``RepositoryLFS/isEnabled()``。
    public let isEnabled: Bool

    /// Git LFS 可以执行，且版本不低于 ``RepositoryLFS/minimumVersion``。
    public var isSupported: Bool {
        version.map(RepositoryLFS.isSupported) ?? false
    }

    /// 创建状态；读取与测试使用。
    public init(version: String?, isEnabled: Bool) {
        self.version = version
        self.isEnabled = isEnabled
    }
}

// MARK: - LFSError

/// LFS 操作不能当作成功的情形。
public enum LFSError: Error, Sendable, Equatable {
    /// 仓库所在机器上找不到 Git LFS、它不能执行，或版本低于 ``RepositoryLFS/minimumVersion``；带上 `git lfs version` 的原始输出。
    case unavailable(GitCommandResult)

    /// 停止跟踪之后 `.gitattributes` 里仍留着这些规则：Git LFS 认不出转义了通配符的规则。
    case patternsRemain([String])
}

// MARK: - RepositoryLFS

/// 仓库的 Git LFS：可用性与版本、启用、跟踪规则，以及 LFS 对象的获取、拉取与推送，都在仓库所在的机器上执行。
///
/// 全部逻辑委托给 Rust 核心：每个写操作先确认 Git LFS 可用且版本足够，不让普通的 Git 成功被当成 LFS 成功。
public struct RepositoryLFS: Sendable {
    /// 支持的最低版本：逐字跟踪文件名的 `track --filename` 从 2.9.0 开始提供。
    public static let minimumVersion = [2, 9, 0]

    /// 共享的本机或服务器执行器。
    public let runner: GitRunner

    /// 创建 LFS 服务，不立即执行命令。
    public init(runner: GitRunner) {
        self.runner = runner
    }

    /// `git lfs version` 的第一行是否是不低于 ``minimumVersion`` 的 Git LFS，如 `git-lfs/3.4.0 (GitHub; …)`。
    package static func isSupported(_ version: String) -> Bool {
        ffiLfsIsSupportedVersion(version: version)
    }

    /// 读取 Git LFS 的版本与仓库是否启用了它；找不到 Git LFS 不算失败。
    public func status() async throws -> LFSStatus {
        let value = try await runner.withLfsFFI { ffiRunner, token in
            try await ffiLfsStatus(runner: ffiRunner, cancelToken: token)
        }

        return LFSStatus(ffi: value)
    }

    /// 仓库是否启用了 Git LFS：生效配置里登记了 LFS 的 clean 与 smudge 过滤器，且仓库的 pre-push 钩子调用 `git lfs pre-push`。
    public func isEnabled() async throws -> Bool {
        try await runner.withLfsFFI { ffiRunner, token in
            try await ffiLfsIsEnabled(runner: ffiRunner, cancelToken: token)
        }
    }

    /// 在仓库本地启用 Git LFS：登记过滤器并装上 LFS 的钩子，不改全局配置。
    public func install() async throws {
        try await runner.withLfsFFI { ffiRunner, token in
            try await ffiLfsInstall(runner: ffiRunner, cancelToken: token)
        }
    }

    /// 仓库自己的配置文件里是否登记了 LFS 过滤器；全局配置里的不算。
    public func isInstalledLocally() async throws -> Bool {
        try await runner.withLfsFFI { ffiRunner, token in
            try await ffiLfsIsInstalledLocally(runner: ffiRunner, cancelToken: token)
        }
    }

    /// 撤销在仓库本地启用 Git LFS：去掉本地配置里的过滤器与 LFS 装上的钩子；前提是本地配置里还登记着过滤器。
    public func undoInstall() async throws {
        try await runner.withLfsFFI { ffiRunner, token in
            try await ffiLfsUndoInstall(runner: ffiRunner, cancelToken: token)
        }
    }

    /// 按当前版本的 Git LFS 更新仓库里 LFS 的钩子。
    public func update() async throws {
        try await runner.withLfsFFI { ffiRunner, token in
            try await ffiLfsUpdate(runner: ffiRunner, cancelToken: token)
        }
    }

    /// 把路径模式写进仓库根目录的 `.gitattributes`，此后匹配的文件交给 Git LFS 存放；`.gitattributes` 的改动不自动暂存。
    ///
    /// - Parameter patterns: 路径模式，如 `*.psd`；含空格的模式由 Git LFS 写成转义的形式。
    public func track(_ patterns: [String]) async throws {
        try await runner.withLfsFFI { ffiRunner, token in
            try await ffiLfsTrack(
                runner: ffiRunner,
                patterns: patterns,
                cancelToken: token
            )
        }
    }

    /// 只跟踪这几个文件：路径里的通配符按字面值写进 `.gitattributes`。
    ///
    /// - Parameter paths: 相对仓库根目录的文件路径。
    public func track(files paths: [String]) async throws {
        try await runner.withLfsFFI { ffiRunner, token in
            try await ffiLfsTrackFiles(
                runner: ffiRunner,
                paths: paths,
                cancelToken: token
            )
        }
    }

    /// 从仓库根目录的 `.gitattributes` 去掉路径模式，已经存进 LFS 的文件保持原样。
    ///
    /// - Parameter patterns: `.gitattributes` 里写着的路径模式。
    /// - Throws: 有规则仍然留着时抛出 ``LFSError/patternsRemain(_:)``。
    public func untrack(_ patterns: [String]) async throws {
        try await runner.withLfsFFI { ffiRunner, token in
            try await ffiLfsUntrack(
                runner: ffiRunner,
                patterns: patterns,
                cancelToken: token
            )
        }
    }

    /// 从远端下载当前检出需要的 LFS 对象，不改动工作区。
    ///
    /// - Parameters:
    ///   - remote: 远端名。
    ///   - onOutput: 下载进度。
    public func fetch(from remote: String, onOutput: (@Sendable (GitOutputEvent) -> Void)? = nil) async throws {
        let sink = onOutput.map { GitOperationSinkAdapter(event: { _ in }, onOutput: $0) }

        try await runner.withLfsFFI { ffiRunner, token in
            try await ffiLfsFetch(
                runner: ffiRunner,
                remote: remote,
                sink: sink,
                cancelToken: token
            )
        }
    }

    /// 从远端下载当前检出需要的 LFS 对象，并把工作区里的指针文件换成实际内容。
    ///
    /// - Parameters:
    ///   - remote: 远端名。
    ///   - onOutput: 下载与检出进度。
    public func pull(from remote: String, onOutput: (@Sendable (GitOutputEvent) -> Void)? = nil) async throws {
        let sink = onOutput.map { GitOperationSinkAdapter(event: { _ in }, onOutput: $0) }

        try await runner.withLfsFFI { ffiRunner, token in
            try await ffiLfsPull(
                runner: ffiRunner,
                remote: remote,
                sink: sink,
                cancelToken: token
            )
        }
    }

    /// 把全部本地分支与标签用到的、远端还没有的 LFS 对象推送到远端。
    ///
    /// - Parameters:
    ///   - remote: 远端名。
    ///   - onOutput: 上传进度。
    public func push(to remote: String, onOutput: (@Sendable (GitOutputEvent) -> Void)? = nil) async throws {
        let sink = onOutput.map { GitOperationSinkAdapter(event: { _ in }, onOutput: $0) }

        try await runner.withLfsFFI { ffiRunner, token in
            try await ffiLfsPush(
                runner: ffiRunner,
                remote: remote,
                sink: sink,
                cancelToken: token
            )
        }
    }
}
