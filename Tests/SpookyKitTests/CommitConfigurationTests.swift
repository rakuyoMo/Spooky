import Foundation
import Testing

@testable import SpookyMacAdapters

// MARK: - CommitConfigurationTests

/// 验证 `commitConfiguration`、`applyIdentity`、`applyGlobalIdentity` 与 `clearIdentity` 的 FFI 往返。
struct CommitConfigurationTests {
    /// 读取仓库生效的签名与钩子配置，并往返本地身份改写、清除与隔离全局身份写入。
    @Test("读取提交配置与身份写入 / 清除往返")
    func repositoryConfigurationAndIdentity() async throws {
        let repository = try TemporaryRepository()
        defer { repository.remove() }

        try await repository.initialize()

        let globalConfig = repository.directory.appending(path: ".git/isolated-global-config")
        let runner = GitRunner(
            location: .local(path: repository.directory.path),
            environment: .inherit.updating([
                "GIT_CONFIG_GLOBAL": globalConfig.path,
                "GIT_CONFIG_SYSTEM": "/dev/null",
                "GIT_CONFIG_NOSYSTEM": "1",
                "GIT_CONFIG_PARAMETERS": nil,
                "GIT_CONFIG_COUNT": nil,
            ]),
            transport: repository.transport
        )
        let service = WorkingCopyOperations(runner: runner)

        // 配置可执行钩子并读取初始提交配置。
        let hooks = repository.directory.appending(path: "钩子 [*]")

        try FileManager.default.createDirectory(at: hooks, withIntermediateDirectories: true)
        _ = try await runner.run(["config", "--local", "core.hooksPath", "钩子 [*]"])
        _ = try await runner.run(["config", "--local", "commit.gpgsign", "yes"])

        let hook = hooks.appending(path: "commit-msg")

        try Data("#!/bin/sh\nexit 0\n".utf8).write(to: hook)
        try FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: hook.path)

        let initial = try await service.commitConfiguration()

        #expect(initial.signsCommits)
        #expect(initial.hasCommitHooks)

        // 写入本地身份与 SSH 签名密钥，再清除本地身份（签名配置保持）。
        try await service.applyIdentity(
            name: "-渡边 ' \"",
            email: "-me@example.invalid",
            signingKey: "~/.ssh/key.pub"
        )

        let applied = try await service.commitConfiguration()

        #expect(applied.userName == "-渡边 ' \"")
        #expect(applied.userEmail == "-me@example.invalid")
        #expect(applied.signingKey == "~/.ssh/key.pub")
        #expect(applied.signingFormat == .ssh)

        try await service.clearIdentity()

        let cleared = try await service.commitConfiguration()

        #expect(cleared.userName == nil)
        #expect(cleared.userEmail == nil)
        #expect(cleared.signingKey == "~/.ssh/key.pub")
        #expect(cleared.signingFormat == .ssh)

        // 写入隔离的全局配置并回读确认。
        try await service.applyGlobalIdentity(name: "Global User", email: "global@example.invalid")

        let afterGlobal = try await service.commitConfiguration()

        #expect(afterGlobal.userName == "Global User")
        #expect(afterGlobal.userEmail == "global@example.invalid")
    }
}
