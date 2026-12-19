import Foundation
import Synchronization
import Testing

@testable import SpookyMacAdapters

// MARK: - TagManagementTests

/// 标签签名通过 macOS 回调取得密钥口令。
struct TagManagementTests {
    /// SSH 签名经本机生产路径执行：私钥口令经回调询问；选定的密钥连同签名格式一起生效，不依赖仓库的 gpg.format。
    @Test("SSH 签名标签")
    func sshSignedTag() async throws {
        let fixture = try TemporaryRepository()
        defer { fixture.remove() }

        try await fixture.initialize()
        _ = try await fixture.runner.run(["commit", "--allow-empty", "-m", "root"])

        let keys = URL(fileURLWithPath: "/tmp/spooky-tag-" + UUID().uuidString.prefix(8).lowercased())
        try FileManager.default.createDirectory(
            at: keys,
            withIntermediateDirectories: false,
            attributes: [.posixPermissions: 0o700]
        )
        defer { try? FileManager.default.removeItem(at: keys) }

        let locked = keys.appending(path: "标签 key")
        let open = keys.appending(path: "open")

        for (key, passphrase) in [(locked, "tag-pw"), (open, "")] {
            _ = try await CommandExecutor.execute(
                executable: "/usr/bin/ssh-keygen",
                processArguments: ["-q", "-t", "ed25519", "-N", passphrase, "-C", "spooky-test", "-f", key.path],
                arguments: ["ssh-keygen"]
            )
        }

        _ = try await fixture.runner.run(["config", "--local", "gpg.format", "ssh"])
        _ = try await fixture.runner.run(["config", "--local", "user.signingkey", locked.path + ".pub"])

        // 与临时仓库相同的隔离环境，另外不接入用户的 SSH agent，口令只能经回调取得
        let kinds = Mutex<[RemoteCallbackRequest.Kind]>([])
        var runner = GitRunner(
            location: .local(path: fixture.directory.path),
            executablePath: "/usr/bin/git",
            environment: .inherit.updating([
                "GIT_CONFIG_GLOBAL": "/dev/null",
                "GIT_CONFIG_SYSTEM": "/dev/null",
                "GIT_CONFIG_NOSYSTEM": "1",
                "GIT_CONFIG_PARAMETERS": nil,
                "GIT_CONFIG_COUNT": nil,
                "SSH_AUTH_SOCK": nil,
            ])
        )

        runner.credentialHandler = { request in
            kinds.withLock { $0.append(request.kind) }
            return "tag-pw"
        }

        let tags = RepositoryTags(runner: runner)
        try await tags.create(name: "signed", revision: "HEAD", message: "签名的标签", sign: true)
        #expect(try await Self.text(["cat-file", "-p", "refs/tags/signed"], runner).contains("BEGIN SSH SIGNATURE"))
        #expect(kinds.withLock { $0 } == [.signing])

        // 仓库改回 OpenPGP 也不影响：选定的 SSH 密钥带上自己的签名格式
        _ = try await fixture.runner.run(["config", "--local", "gpg.format", "openpgp"])
        try await tags.create(
            name: "chosen",
            revision: "HEAD",
            message: "选定密钥",
            sign: true,
            signingKey: open.path + ".pub"
        )

        #expect(try await Self.text(["cat-file", "-p", "refs/tags/chosen"], runner).contains("BEGIN SSH SIGNATURE"))
    }
}

// MARK: - Helpers

extension TagManagementTests {
    /// 命令输出去掉末尾换行后的文本。
    private static func text(_ arguments: [String], _ runner: GitRunner) async throws -> String {
        String(decoding: try await runner.run(arguments), as: UTF8.self).trimmingCharacters(in: .newlines)
    }
}
