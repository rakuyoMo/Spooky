import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - RepositorySync

/// 获取、拉取、推送与合并在统一仓库写队列内完成。
public struct RepositorySync: Sendable {
    /// 仓库所在机器的命令执行器。
    public let runner: GitRunner

    /// 创建同步服务；认证由执行器提供。
    public init(runner: GitRunner) {
        self.runner = runner
    }

    /// 确认远端包装器就绪，经协作取消执行同步 FFI 调用，并统一转换服务层错误。
    package func withSyncFFI<T: Sendable>(
        _ operation: @escaping @Sendable (FfiGitRunner, FfiCancelToken) async throws -> T
    ) async throws -> T {
        try await runner.remote?.requireBundledWrapper()
        let ffiRunner = runner.ffi

        do {
            return try await withRustCancellation { token in
                try await operation(ffiRunner, token)
            }
        } catch {
            throw RustErrorMapping.mapSyncError(error)
        }
    }

    /// nil 表示全部远端，跳过设了 `skipFetchAll` 的远端；每个远端都使用 porcelain，并持续转发 stderr 进度。
    ///
    /// - Parameters:
    ///   - remote: 指定的远端；明确指定时即使设了 `skipFetchAll` 也照常获取。
    ///   - prune: 清理远端已删除的跟踪引用。
    ///   - allTags: 在默认 refspec 之外获取全部标签。
    ///   - submodules: 同时获取全部已检出子模块的新提交。
    ///   - onRemote: 每个远端开始获取前调用，参数是远端名；子模块的获取接在最后一个远端之后。
    public func fetch(
        remote: String? = nil,
        prune: Bool = false,
        allTags: Bool = false,
        submodules: Bool = false,
        onRemote: (@Sendable (String) -> Void)? = nil,
        onOutput: (@Sendable (GitOutputEvent) -> Void)? = nil
    ) async throws -> [RemoteReferenceUpdate] {
        let sink = SyncEventSinkAdapter.makeIfNeeded(onRemote: onRemote, onOutput: onOutput)

        let updates = try await withSyncFFI { ffiRunner, token in
            try await syncFetch(
                runner: ffiRunner,
                remote: remote,
                prune: prune,
                allTags: allTags,
                submodules: submodules,
                sink: sink,
                cancelToken: token
            )
        }

        return try RemoteReferenceUpdate.mapFFI(updates, context: "fetch --porcelain")
    }

    /// 自动获取可以获取的远端：去掉设了 `skipFetchAll` 的；本机仓库再去掉地址解析不出主机的，规则见 ``RemoteAddress/host(in:)``。
    ///
    /// 地址取 `remote get-url` 的结果，即经 `url.<base>.insteadOf` 改写后的第一个地址；读不出地址时按解析不出主机处理。
    ///
    /// - Parameters:
    ///   - remotes: 到期的远端，结果保持它们的顺序。
    ///   - requiresHost: 本机仓库传 true；服务器仓库的地址由服务器上的 Git 解释，不在这里判断。
    public func autoFetchTargets(
        among remotes: [String],
        requiresHost: Bool
    ) async throws -> [String] {
        try await withSyncFFI { ffiRunner, token in
            try await syncAutoFetchTargets(
                runner: ffiRunner,
                remotes: remotes,
                requiresHost: requiresHost,
                cancelToken: token
            )
        }
    }

    /// 获取选定分支后显式执行 merge 或 rebase，两个阶段共用同一写锁。
    ///
    /// 已跟踪的文件有改动或冲突时不开始；只有未跟踪的文件时照常执行，会覆盖同名未跟踪文件时由 Git 拒绝。
    public func pull(
        remote: String? = nil,
        branch: String? = nil,
        rebase: Bool,
        verifySignatures: Bool = false,
        skipHooks: Bool = false,
        onOutput: (@Sendable (GitOutputEvent) -> Void)? = nil
    ) async throws {
        let sink = SyncEventSinkAdapter.makeIfNeeded(onOutput: onOutput)

        try await withSyncFFI { ffiRunner, token in
            try await syncPull(
                runner: ffiRunner,
                remote: remote,
                branch: branch,
                rebase: rebase,
                verifySignatures: verifySignatures,
                skipHooks: skipHooks,
                sink: sink,
                cancelToken: token
            )
        }
    }

    /// 预览不改动工作树；merge-tree 生成的临时树对象仍由仓库队列串行调度。
    public func previewMerge(_ revision: String) async throws -> MergePreview {
        let preview = try await withSyncFFI { ffiRunner, token in
            try await syncPreviewMerge(
                runner: ffiRunner,
                revision: revision,
                cancelToken: token
            )
        }

        return MergePreview(ffi: preview)
    }

    /// 合并，停在待解决的冲突上时不当作失败。
    ///
    /// - Returns: 停在待解决的冲突上时为 ``MergeOutcome/conflicts``；其它失败照原样抛出 Git 的错误。
    @discardableResult
    public func merge(
        _ revision: String,
        options: MergeOptions = MergeOptions(),
        onOutput: (@Sendable (GitOutputEvent) -> Void)? = nil
    ) async throws -> MergeOutcome {
        let ffiOptions = options.ffiValue
        let sink = SyncEventSinkAdapter.makeIfNeeded(onOutput: onOutput)

        let outcome = try await withSyncFFI { ffiRunner, token in
            try await syncMerge(
                runner: ffiRunner,
                revision: revision,
                options: ffiOptions,
                sink: sink,
                cancelToken: token
            )
        }

        return MergeOutcome(ffi: outcome)
    }
}
