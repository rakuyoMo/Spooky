import Foundation
import SpookyDomain

// MARK: - Reading

extension WorkingCopyOperations {
    /// 读取提交配置与钩子；钩子路径经 `rev-parse --git-path` 解析，已包含 `core.hooksPath`。
    public func commitConfiguration() async throws -> CommitConfiguration {
        async let config = runner.execute(
            ["config", "-z", "--get-regexp", CommitConfiguration.pattern],
            acceptedExitCodes: [0, 1]
        )
        async let located = runner.run(
            ["rev-parse", "--path-format=absolute"]
                + CommitConfiguration.hooks.flatMap { ["--git-path", "hooks/" + $0] }
        )

        let paths = String(decoding: try await located, as: UTF8.self)
            .split(separator: "\n")
            .map(String.init)

        guard paths.count == CommitConfiguration.hooks.count else {
            throw RepositoryReadError.malformedOutput("hook paths")
        }

        let present = try await RepositoryFiles(runner: runner).inspect(paths, checking: .hook)

        return try CommitConfiguration.parse(
            await config.standardOutput,
            hasCommitHooks: present.contains(true)
        )
    }

    /// 选用身份档案：改写当前仓库本地配置的提交人身份，档案带签名密钥时同时写入密钥与对应的签名格式。
    ///
    /// - Parameters:
    ///   - name: 写入 `user.name` 的姓名。
    ///   - email: 写入 `user.email` 的邮箱。
    ///   - signingKey: 写入 `user.signingkey` 的密钥；为 nil 时不改动签名配置。
    public func applyIdentity(name: String, email: String, signingKey: String?) async throws {
        let signing = signingKey.map {
            [("user.signingkey", $0), ("gpg.format", SigningFormat(key: $0).rawValue)]
        }
        let entries = [("user.name", name), ("user.email", email)] + (signing ?? [])

        // 几项配置在同一仓库写锁中依次写入，值经独立参数传递，以短横线开头也不会被当作选项。
        try await runner.writeTransaction { runner in
            for (key, value) in entries {
                _ = try await runner.run(["config", "--local", "--replace-all", "--", key, value])
            }
        }
    }
}
