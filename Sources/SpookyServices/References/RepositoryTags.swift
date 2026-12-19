import SpookyCoreBindings
import SpookyDomain

// MARK: - RepositoryTags

/// 仓库标签的新建、删除与推送。
public struct RepositoryTags: Sendable {
    /// 仓库的共享执行器。
    public let runner: GitRunner

    /// 创建服务，留待调用时执行 Git 操作。
    public init(runner: GitRunner) {
        self.runner = runner
    }

    /// 新建轻量、附注或签名标签；说明经标准输入写入，保留以 “#” 开头的行。
    public func create(
        name: String,
        revision: String,
        message: String,
        sign: Bool,
        signingKey: String? = nil
    ) async throws {
        try await runner.withReferenceFFI { token in
            try await tagsCreate(
                runner: runner.ffi,
                name: name,
                revision: revision,
                message: message,
                sign: sign,
                signingKey: signingKey,
                cancelToken: token
            )
        }
    }

    /// 用一条命令删除指定本地标签。
    public func delete(_ names: [String]) async throws {
        try await runner.withReferenceFFI { token in
            try await tagsDelete(runner: runner.ffi, names: names, cancelToken: token)
        }
    }

    /// 一次推送删除指定远端标签。
    public func deleteRemote(
        _ names: [String],
        on remote: String,
        onOutput: (@Sendable (GitOutputEvent) -> Void)? = nil
    ) async throws {
        // Rust 仍按命令执行次序流出进度，由调用方同步转发到活动记录。
        let sink = onOutput.map { GitOperationSinkAdapter(event: { _ in }, onOutput: $0) }

        try await runner.withReferenceFFI { token in
            try await tagsDeleteRemote(
                runner: runner.ffi,
                names: names,
                remote: remote,
                sink: sink,
                cancelToken: token
            )
        }
    }

    /// 推送同名标签，并将逐条结果写入本次写操作的 ``PushLog``。
    public func publish(
        _ name: String,
        to remote: String,
        skipHooks: Bool = false,
        onOutput: (@Sendable (GitOutputEvent) -> Void)? = nil
    ) async throws {
        // Rust 仍按命令执行次序流出进度，由调用方同步转发到活动记录。
        let sink = onOutput.map { GitOperationSinkAdapter(event: { _ in }, onOutput: $0) }

        try await runner.withReferenceFFI { token in
            try await tagsPublish(
                runner: runner.ffi,
                name: name,
                remote: remote,
                skipHooks: skipHooks,
                sink: sink,
                cancelToken: token
            )
        }
    }

    /// 推送全部本地标签。
    public func pushAll(
        to remote: String,
        onOutput: (@Sendable (GitOutputEvent) -> Void)? = nil
    ) async throws {
        // Rust 仍按命令执行次序流出进度，由调用方同步转发到活动记录。
        let sink = onOutput.map { GitOperationSinkAdapter(event: { _ in }, onOutput: $0) }

        try await runner.withReferenceFFI { token in
            try await tagsPushAll(runner: runner.ffi, remote: remote, sink: sink, cancelToken: token)
        }
    }
}
