import Foundation
import Synchronization
import Testing

@testable import SpookyMacAdapters

// MARK: - GitCredentialScopesTests

/// 账号实例与关联远端的 HTTPS 地址只问 Spooky 的凭据助手：由 `TransportRuntime.credentialScopes` 配置，
/// 经 `credentialHandler` 与真实 `spooky-callback` 二进制完成往返。
struct GitCredentialScopesTests {
    /// 包装器的 `credential` 入口：get 只把地址交给中继，回答原样成为凭据，凭据里的令牌在输出中被遮住；
    /// 无回答时包装器什么都不输出，Git 改问 askpass，提示里带着路径；erase 只交地址，Git 带来的密码不离开包装器；store 不发请求。
    @Test("包装器：get 的回答与遮挡、改问 askpass、erase 与 store")
    func wrapper() async throws {
        let fixture = try TemporaryRepository()
        defer { fixture.remove() }

        fixture.transport.credentialScopes = ["https://example.com"]

        // get：中继的回答成为凭据，只遮令牌，用户名照常输出
        let requests = Mutex<[RemoteCallbackRequest]>([])
        var answering = try Self.credentialRunner(fixture, command: "fill", fields: "")

        answering.credentialHandler = { request in
            requests.withLock { $0.append(request) }

            return request.kind == .credential
                ? "username=oauth2\npassword=account-token\n"
                : nil
        }

        let answered = try await answering.execute(["fetch", "--porcelain"])
        let output = String(decoding: answered.standardOutput, as: UTF8.self)

        #expect(output.contains("username=oauth2\npassword=[REDACTED]"))
        #expect(!output.contains("account-token"))

        let request = try #require(requests.withLock { $0 }.first)

        #expect(requests.withLock { $0.count } == 1)
        #expect(request.kind == .credential)
        #expect(request.prompt == "get")
        #expect(request.content == "https://example.com/owner/repo.git")

        // 中继不回答时 Git 改问 askpass
        let prompts = Mutex<[String]>([])
        var asking = try Self.credentialRunner(fixture, command: "fill", fields: "")

        asking.credentialHandler = { request in
            guard request.kind == .askpass else {
                return nil
            }

            prompts.withLock { $0.append(request.prompt) }

            return request.prompt.hasPrefix("Username")
                ? "typed-user"
                : "typed-password"
        }

        let typed = try await asking.execute(["fetch", "--porcelain"])

        #expect(String(decoding: typed.standardOutput, as: UTF8.self).contains("username=typed-user"))
        #expect(prompts.withLock { $0 }.first == "Username for 'https://example.com/owner/repo.git': ")

        // erase 只把地址交给中继；store 不发请求
        let recorded = Mutex<[RemoteCallbackRequest]>([])
        let fields = "username=oauth2\npassword=account-token\n"

        for command in ["reject", "approve"] {
            var runner = try Self.credentialRunner(fixture, command: command, fields: fields)

            runner.credentialHandler = { request in
                recorded.withLock { $0.append(request) }

                return ""
            }

            _ = try await runner.execute(["fetch", "--porcelain"])
        }

        #expect(recorded.withLock { $0 }.map(\.prompt) == ["erase"])
        #expect(recorded.withLock { $0 }.first?.content == "https://example.com/owner/repo.git")
    }
}

// MARK: - Helpers

extension GitCredentialScopesTests {
    /// 经凭据中继执行的临时 git 程序：去掉最后的 `fetch --porcelain`，带着同样的 `-C` 与 `-c` 配置向真实的 Git 执行一次
    /// `credential <command>`。
    ///
    /// - Parameters:
    ///   - command: `fill`、`reject` 或 `approve`。
    ///   - fields: 地址之外交给 Git 的字段，如用户名与密码。
    private static func credentialRunner(
        _ fixture: TemporaryRepository,
        command: String,
        fields: String
    ) throws -> GitRunner {
        let executable = fixture.directory.appending(path: "git-credential-\(command)").path

        let script = """
            #!/bin/sh
            count=$(($# - 2))
            index=0
            for argument do
                shift
                index=$((index + 1))
                if [ "$index" -le "$count" ]; then set -- "$@" "$argument"; fi
            done
            printf 'protocol=https\\nhost=example.com\\npath=owner/repo.git\\n%s\\n' \(GitRunner.shellQuoted(fields)) \\
                | /usr/bin/git "$@" credential \(command)
            """

        try Data(script.utf8).write(to: URL(fileURLWithPath: executable))
        try FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: executable)

        return fixture.runner(at: fixture.directory.path, executable: executable)
    }
}
