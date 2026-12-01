import Foundation
import SpookyDomain

// MARK: - RepositoryRemotes

/// 远端的增删改名、地址、refspec 与自动获取排除项；配置只写仓库自己的 `.git/config`。
public struct RepositoryRemotes: Sendable {
    /// 本机与服务器使用相同参数协议。
    public let runner: GitRunner

    /// 创建远端服务，不执行隐式操作。
    public init(runner: GitRunner) {
        self.runner = runner
    }

    /// 一次读取全部远端的设置；没有远端时为空。
    public func configurations() async throws -> [RemoteConfiguration] {
        let result = try await runner.execute(
            ["config", "-z", "--get-regexp", "^remote\\."],
            acceptedExitCodes: [0, 1]
        )

        return try RemoteConfiguration.parse(result.standardOutput)
    }

    /// 确认地址能连上并通过认证：列一次远端分支，凭据经回调询问；服务器仓库在服务器上连接。
    public func checkConnection(
        to url: String,
        onOutput: (@Sendable (GitOutputEvent) -> Void)? = nil
    ) async throws {
        try RepositoryReferences.validate(url: url)
        _ = try await runner.execute(["ls-remote", "--heads", "--", url], onOutput: onOutput)
    }

    /// 先确认地址能连上，再添加远端；不获取远端分支。
    public func add(
        name: String,
        url: String,
        onOutput: (@Sendable (GitOutputEvent) -> Void)? = nil
    ) async throws {
        try await runner.writeTransaction { runner in
            let service = Self(runner: runner)

            try await RepositoryReferences(runner: runner).validate(remote: name)
            try await service.checkConnection(to: url, onOutput: onOutput)
            _ = try await runner.run(["remote", "add", "--", name, url])
        }
    }

    /// 删除远端：Git 一并删除它的远端跟踪分支，以及本地分支对它的跟踪设置。
    public func remove(_ name: String) async throws {
        guard !name.isEmpty else {
            throw RepositoryReadError.invalidQuery
        }

        _ = try await runner.run(["remote", "remove", "--", name])
    }

    /// 重命名远端，远端跟踪分支与本地分支的跟踪设置随之改名。
    ///
    /// 只差大小写时经一个临时名字中转两次：引用以文件保存时，大小写不敏感的文件系统会把新旧名字当成同一个目录。
    public func rename(_ name: String, to newName: String) async throws {
        try await runner.writeTransaction { runner in
            try await RepositoryReferences(runner: runner).validate(remote: newName)

            guard name.lowercased() == newName.lowercased(), name != newName else {
                _ = try await runner.run(["remote", "rename", "--", name, newName])
                return
            }

            let temporary = newName + "-" + UUID().uuidString.lowercased()
            _ = try await runner.run(["remote", "rename", "--", name, temporary])
            _ = try await runner.run(["remote", "rename", "--", temporary, newName])
        }
    }

    /// 修改获取地址或推送地址；先确认新地址能连上。
    ///
    /// - Parameter push: 为 true 时写 `pushurl`，否则写 `url`；多个值一并换成这一个。
    public func setURL(
        _ url: String,
        of name: String,
        push: Bool,
        onOutput: (@Sendable (GitOutputEvent) -> Void)? = nil
    ) async throws {
        try await runner.writeTransaction { runner in
            let service = Self(runner: runner)

            try await RepositoryReferences(runner: runner).validate(remote: name)
            try await service.checkConnection(to: url, onOutput: onOutput)
            _ = try await runner.run(["config", "--local", "--replace-all", service.key(name, push ? "pushurl" : "url"), url])
        }
    }

    /// 删除推送地址，此后推送用获取地址。
    public func unsetPushURL(of name: String) async throws {
        try await unset(key(name, "pushurl"))
    }

    /// 添加一条 refspec，排在已有的之后。
    public func addRefspec(_ refspec: String, to name: String, push: Bool) async throws {
        try await runner.writeTransaction { runner in
            let service = Self(runner: runner)

            try await RepositoryReferences(runner: runner).validate(refspec: refspec, push: push)
            _ = try await runner.run(["config", "--local", "--add", service.key(name, push ? "push" : "fetch"), refspec])
        }
    }

    /// 把一条 refspec 换成新值；按原值精确匹配，同名远端的其它 refspec 不动。
    public func replaceRefspec(_ refspec: String, with newValue: String, in name: String, push: Bool) async throws {
        try await runner.writeTransaction { runner in
            let service = Self(runner: runner)

            try await RepositoryReferences(runner: runner).validate(refspec: newValue, push: push)
            _ = try await runner.run([
                "config", "--local", "--fixed-value", "--replace-all", service.key(name, push ? "push" : "fetch"), newValue,
                refspec,
            ])
        }
    }

    /// 删除一条 refspec；按原值精确匹配。
    public func removeRefspec(_ refspec: String, from name: String, push: Bool) async throws {
        _ = try await runner.execute(
            ["config", "--local", "--fixed-value", "--unset-all", key(name, push ? "push" : "fetch"), refspec],
            acceptedExitCodes: [0, 5]
        )
    }

    /// 设置自动获取与获取全部远端时是否跳过这个远端；不跳过时删除这个键。
    public func setSkipsFetchAll(_ skips: Bool, for name: String) async throws {
        guard skips else {
            try await unset(key(name, "skipFetchAll"))
            return
        }

        _ = try await runner.run(["config", "--local", "--bool", key(name, "skipFetchAll"), "true"])
    }

    /// 远端配置键 `remote.<名称>.<变量>`。
    private func key(_ name: String, _ variable: String) -> String {
        "remote." + name + "." + variable
    }

    /// 键本来就不存在时 Git 以 5 退出，结果与删除成功相同。
    private func unset(_ key: String) async throws {
        _ = try await runner.execute(["config", "--local", "--unset-all", key], acceptedExitCodes: [0, 5])
    }
}
