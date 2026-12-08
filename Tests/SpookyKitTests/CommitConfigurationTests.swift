import Foundation
import Testing

@testable import SpookyMacAdapters

/// 提交区据以判断签名、注释与钩子的配置，必须与 Git 实际采用的值一致。
struct CommitConfigurationTests {

    /// 真实仓库里的签名配置与钩子：钩子经 core.hooksPath 定位，不可执行的钩子 Git 会忽略；
    /// 选用档案只改写本仓库的配置，以短横线开头的值不会被当作选项，没有密钥时不动签名配置。
    @Test("读取仓库的签名配置与提交钩子，选用身份档案")
    func repositoryConfiguration() async throws {
        let repository = try TemporaryRepository()
        defer { repository.remove() }

        try await repository.initialize()
        let service = WorkingCopyOperations(runner: repository.runner)
        let config = { (key: String) in
            String(decoding: try await repository.runner.run(["config", "--local", "--get", key]), as: UTF8.self)
                .trimmingCharacters(in: .newlines)
        }

        _ = try await repository.runner.run(["config", "--local", "commit.gpgsign", "yes"])
        _ = try await repository.runner.run(["config", "--local", "user.signingkey", "0123ABCD"])
        #expect(try await service.commitConfiguration().signsCommits)
        #expect(try await service.commitConfiguration().signingKey == "0123ABCD")
        #expect(try await !service.commitConfiguration().hasCommitHooks)

        // 相对 core.hooksPath 以工作区根为基准；只有可执行的钩子才算启用
        let hooks = repository.directory.appending(path: "钩子 [*]")
        try FileManager.default.createDirectory(at: hooks, withIntermediateDirectories: true)
        _ = try await repository.runner.run(["config", "--local", "core.hooksPath", "钩子 [*]"])

        let hook = hooks.appending(path: "commit-msg")
        try Data("#!/bin/sh\nexit 0\n".utf8).write(to: hook)
        #expect(try await !service.commitConfiguration().hasCommitHooks)

        try FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: hook.path)
        #expect(try await service.commitConfiguration().hasCommitHooks)

        // 选用带密钥的档案，签名格式按密钥写法取 SSH
        try await service.applyIdentity(
            name: "-渡边 ' \"",
            email: "-me@example.invalid",
            signingKey: "~/.ssh/key.pub"
        )
        #expect(try await config("user.name") == "-渡边 ' \"")
        #expect(try await config("user.email") == "-me@example.invalid")
        #expect(try await config("user.signingkey") == "~/.ssh/key.pub")
        #expect(try await config("gpg.format") == "ssh")

        // 再选用没有密钥的档案，签名配置保持
        try await service.applyIdentity(name: "Second", email: "second@example.invalid", signingKey: nil)
        #expect(try await config("user.name") == "Second")
        #expect(try await config("user.signingkey") == "~/.ssh/key.pub")

        let configuration = try await service.commitConfiguration()
        #expect(configuration.userName == "Second")
        #expect(configuration.signingFormat == .ssh)
    }
}
