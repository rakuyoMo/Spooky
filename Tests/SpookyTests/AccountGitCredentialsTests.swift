import Foundation
import Testing

@testable import Spooky
@testable import SpookyMacAdapters

// MARK: - AccountGitCredentialsTests

/// Git 凭据助手的 Swift 桥接、作用域同步与 `RemoteCallbackRequest` 往返测试。
/// 完整作用域去重、手动关联归一化与跨操作 `erase` 隔离由 Rust `crates/spooky-core/src/engine/tests.rs` 承担。
@MainActor
struct AccountGitCredentialsTests {
    /// `AccountGitCredentials` 绑定 `TransportRuntime` 后同步凭据作用域，并经 `RemoteCallbackRequest` 回答与标记拒绝。
    @Test("凭据作用域同步与 RemoteCallbackRequest 往返")
    func bridgeRoundTripAndScopeSync() async throws {
        let directory = FileManager.default.temporaryDirectory
            .appending(path: "spooky-account-git-credentials-" + UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: directory) }

        let defaults = try #require(UserDefaults(suiteName: directory.appending(path: "defaults").path))
        let persistence = UserDefaultsPersistence(defaults: defaults)
        let accounts = HostingAccounts(persistence: persistence, credentials: MemoryCredentials())
        let credentials = AccountGitCredentials(accounts: accounts, persistence: persistence)
        let transport = TransportRuntime()

        let user = HostingUser(username: "rakuyo", name: nil)
        try accounts.save(user, on: .github, authentication: .oauth, token: "gho_token")

        credentials.start(transport: transport)
        #expect(transport.credentialScopes == ["https://github.com"])

        let address = "https://github.com/o/r.git"
        let op = UUID().uuidString
        let getRequest = RemoteCallbackRequest(
            host: "/tmp/repository",
            id: UUID().uuidString,
            operation: op,
            kind: .credential,
            prompt: "get",
            content: address,
            isInteractive: true
        )
        #expect(await credentials.respond(to: getRequest) == "username=rakuyo\npassword=gho_token\n")

        let eraseRequest = RemoteCallbackRequest(
            host: "/tmp/repository",
            id: UUID().uuidString,
            operation: op,
            kind: .credential,
            prompt: "erase",
            content: address,
            isInteractive: true
        )
        _ = await credentials.respond(to: eraseRequest)

        let prompt = "Password for 'https://rakuyo@github.com/o/r.git': "
        #expect(credentials.rejectedAccount(forPrompt: prompt)?.username == "rakuyo")
        #expect(await credentials.respond(to: getRequest) == nil)
    }
}
