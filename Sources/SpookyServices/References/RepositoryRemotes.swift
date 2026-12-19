import SpookyCoreBindings
import SpookyDomain

// MARK: - RepositoryRemotes

/// 仓库远端的配置、连接与管理。
public struct RepositoryRemotes: Sendable {
    /// 仓库的共享执行器。
    public let runner: GitRunner

    /// 创建服务，留待调用时执行 Git 操作。
    public init(runner: GitRunner) {
        self.runner = runner
    }

    /// 读出配置键中的远端名，供撤销记录按字面名称匹配。
    package static func remoteName(inKey key: String) -> String? {
        remoteNameInKey(key: key)
    }

    /// 读取各远端的配置。
    public func configurations() async throws -> [RemoteConfiguration] {
        let values = try await runner.withReferenceFFI { token in
            try await remotesConfigurations(runner: runner.ffi, cancelToken: token)
        }

        return values.map { value in
            var configuration = RemoteConfiguration(name: value.name)
            configuration.urls = value.urls

            // swiftformat:disable:next acronyms
            configuration.pushURLs = value.pushUrls
            configuration.fetchRefspecs = value.fetchRefspecs
            configuration.pushRefspecs = value.pushRefspecs
            configuration.skipsFetchAll = value.skipsFetchAll
            return configuration
        }
    }

    /// 在仓库所在的机器上确认地址能连上并通过认证。
    public func checkConnection(
        to url: String,
        onOutput: (@Sendable (GitOutputEvent) -> Void)? = nil
    ) async throws {
        // Rust 仍按命令执行次序流出进度，由调用方同步转发到活动记录。
        let sink = onOutput.map { GitOperationSinkAdapter(event: { _ in }, onOutput: $0) }

        try await runner.withReferenceFFI { token in
            try await remotesCheckConnection(
                runner: runner.ffi,
                url: url,
                sink: sink,
                cancelToken: token
            )
        }
    }

    /// 确认地址能连上后添加远端。
    public func add(
        name: String,
        url: String,
        onOutput: (@Sendable (GitOutputEvent) -> Void)? = nil
    ) async throws {
        // Rust 仍按命令执行次序流出进度，由调用方同步转发到活动记录。
        let sink = onOutput.map { GitOperationSinkAdapter(event: { _ in }, onOutput: $0) }

        try await runner.withReferenceFFI { token in
            try await remotesAdd(
                runner: runner.ffi,
                name: name,
                url: url,
                sink: sink,
                cancelToken: token
            )
        }
    }

    /// 删除远端及其跟踪分支和本地分支的跟踪设置。
    public func remove(_ name: String) async throws {
        try await runner.withReferenceFFI { token in
            try await remotesRemove(runner: runner.ffi, name: name, cancelToken: token)
        }
    }

    /// 重命名远端及其跟踪分支。
    public func rename(_ name: String, to newName: String) async throws {
        try await runner.withReferenceFFI { token in
            try await remotesRename(
                runner: runner.ffi,
                name: name,
                newName: newName,
                cancelToken: token
            )
        }
    }

    /// 确认新地址能连上后替换获取或推送地址。
    public func setURL(
        _ url: String,
        of name: String,
        push: Bool,
        onOutput: (@Sendable (GitOutputEvent) -> Void)? = nil
    ) async throws {
        // Rust 仍按命令执行次序流出进度，由调用方同步转发到活动记录。
        let sink = onOutput.map { GitOperationSinkAdapter(event: { _ in }, onOutput: $0) }

        try await runner.withReferenceFFI { token in
            // swiftformat:disable:next acronyms
            try await remotesSetUrl(
                runner: runner.ffi,
                url: url,
                name: name,
                push: push,
                sink: sink,
                cancelToken: token
            )
        }
    }

    /// 删除推送地址，此后推送用获取地址。
    public func unsetPushURL(of name: String) async throws {
        try await runner.withReferenceFFI { token in
            // swiftformat:disable:next acronyms
            try await remotesUnsetPushUrl(runner: runner.ffi, name: name, cancelToken: token)
        }
    }

    /// 追加一条 refspec。
    public func addRefspec(_ refspec: String, to name: String, push: Bool) async throws {
        try await runner.withReferenceFFI { token in
            try await remotesAddRefspec(
                runner: runner.ffi,
                refspec: refspec,
                name: name,
                push: push,
                cancelToken: token
            )
        }
    }

    /// 按原值精确匹配并替换 refspec。
    public func replaceRefspec(
        _ refspec: String,
        with newValue: String,
        in name: String,
        push: Bool
    ) async throws {
        try await runner.withReferenceFFI { token in
            try await remotesReplaceRefspec(
                runner: runner.ffi,
                refspec: refspec,
                newValue: newValue,
                name: name,
                push: push,
                cancelToken: token
            )
        }
    }

    /// 按原值精确匹配并删除 refspec。
    public func removeRefspec(_ refspec: String, from name: String, push: Bool) async throws {
        try await runner.withReferenceFFI { token in
            try await remotesRemoveRefspec(
                runner: runner.ffi,
                refspec: refspec,
                name: name,
                push: push,
                cancelToken: token
            )
        }
    }

    /// 设置自动获取与获取全部远端时是否跳过这个远端。
    public func setSkipsFetchAll(_ skips: Bool, for name: String) async throws {
        try await runner.withReferenceFFI { token in
            try await remotesSetSkipsFetchAll(
                runner: runner.ffi,
                skips: skips,
                name: name,
                cancelToken: token
            )
        }
    }
}
