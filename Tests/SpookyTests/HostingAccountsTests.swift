import Foundation
import SpookyMacAdapters
import Synchronization
import Testing

@testable import Spooky

// MARK: - HostingAccountsTests

/// 托管账号表现层 `@Observable` 绑定、macOS `UserDefaults` / 钥匙串适配器及 `HostingClient` 动态续期请求头集成测试。
/// 完整序列化、并发续期串行化与错误隔离由 Rust `crates/spooky-core/src/engine/tests.rs` 承担。
@MainActor
struct HostingAccountsTests {
    /// 保存、重加载、移除与 `onChanged` 回调在 `UserDefaults` 与凭据存储间同步，且令牌不进入偏好。
    @Test("@Observable 账号状态与 UserDefaults / 凭据存储同步")
    func observablePersistenceAndKeychainSync() throws {
        let (defaults, directory) = try Self.defaults()
        defer { try? FileManager.default.removeItem(at: directory) }

        let credentials = MemoryCredentials()
        let accounts = HostingAccounts(defaults: defaults, credentials: credentials)

        var changeNotifications = 0
        accounts.onChanged = { changeNotifications += 1 }

        let account = try accounts.save(
            HostingUser(username: "rakuyo", name: "鸡翅"),
            on: .github,
            authentication: .oauth,
            token: "gho_secret"
        )

        #expect(accounts.items == [account])
        #expect(changeNotifications == 1)
        #expect(credentials.token(for: account) == "gho_secret")

        let stored = try #require(defaults.data(forKey: HostingAccounts.key))
        #expect(!String(decoding: stored, as: UTF8.self).contains("gho_secret"))

        let reloaded = HostingAccounts(defaults: defaults, credentials: credentials)
        #expect(reloaded.items == [account])

        // 写凭据失败时回滚，不改内存与偏好
        credentials.failure.withLock { $0 = .exit(36) }
        #expect(throws: HostingAccountStoreError.secretStore(.exit(36))) {
            try accounts.save(
                HostingUser(username: "rakuyo", name: nil),
                on: .github,
                authentication: .oauth,
                token: "t"
            )
        }

        credentials.failure.withLock { $0 = nil }
        try accounts.remove(account)
        #expect(accounts.items.isEmpty)
        #expect(credentials.token(for: account) == nil)
    }

    /// `HostingClient` 通过 `URLSession` 发出请求时自动携带经 Rust 续期后的访问令牌。
    @Test("HostingClient 携带动态续期令牌发起 URLSession 请求")
    func clientSendsRenewedBearerToken() async throws {
        let (defaults, directory) = try Self.defaults()
        defer { try? FileManager.default.removeItem(at: directory) }

        let credentials = MemoryCredentials()
        let accounts = HostingAccounts(
            defaults: defaults,
            credentials: credentials,
            session: GitHubTokenStub.session()
        ) { _, _ in
            OAuthToken(accessToken: "ghu_2", refreshToken: "ghr_2", expiresAt: Date().addingTimeInterval(28_800))
        }

        let account = try accounts.save(
            HostingUser(username: "rakuyo", name: nil),
            on: .github,
            authentication: .oauth,
            token: OAuthToken(accessToken: "ghu_1", refreshToken: "ghr_1", expiresAt: Date().addingTimeInterval(30))
        )

        GitHubTokenStub.reset()
        let client = try #require(accounts.client(for: account))
        #expect(try await client.currentUser().username == "rakuyo")
        #expect(GitHubTokenStub.authorizations() == ["Bearer ghu_2"])
    }
}

// MARK: - GitHubTokenStub

/// 截获 GitHub 当前用户接口并记录请求里的 Authorization 头，用于核对客户端实际发出的访问令牌。
private final class GitHubTokenStub: URLProtocol {
    /// 收到的 Authorization 头，按先后记录。
    private static let headers = Mutex<[String]>([])

    /// 清空已记录的请求头。
    static func reset() {
        headers.withLock { $0 = [] }
    }

    /// 读出收到的 Authorization 头。
    static func authorizations() -> [String] {
        headers.withLock { $0 }
    }

    /// 只经这个协议发请求的会话。
    static func session() -> URLSession {
        let configuration = URLSessionConfiguration.ephemeral
        configuration.protocolClasses = [GitHubTokenStub.self]
        return URLSession(configuration: configuration)
    }

    /// 接管经该会话发出的所有请求。
    override class func canInit(with _: URLRequest) -> Bool { true }

    /// 请求原样使用。
    override class func canonicalRequest(for request: URLRequest) -> URLRequest { request }

    /// 记录认证头并回传固定用户 JSON。
    override func startLoading() {
        Self.headers.withLock { $0.append(request.value(forHTTPHeaderField: "Authorization") ?? "") }

        guard
            let url = request.url,
            let response = HTTPURLResponse(url: url, statusCode: 200, httpVersion: "HTTP/1.1", headerFields: nil)
        else {
            client?.urlProtocol(self, didFailWithError: URLError(.badServerResponse))
            return
        }

        client?.urlProtocol(self, didReceive: response, cacheStoragePolicy: .notAllowed)
        client?.urlProtocol(self, didLoad: Data(#"{"login":"rakuyo","name":null}"#.utf8))
        client?.urlProtocolDidFinishLoading(self)
    }

    /// 没有需要停止的工作。
    override func stopLoading() { }
}

// MARK: - Helpers

extension HostingAccountsTests {
    /// 独立的偏好域与它所在的临时目录；用例结束时删掉目录。
    private static func defaults() throws -> (UserDefaults, URL) {
        let directory = FileManager.default.temporaryDirectory
            .appending(path: "spooky-hosting-accounts-" + UUID().uuidString)

        return (try #require(UserDefaults(suiteName: directory.appending(path: "defaults").path)), directory)
    }
}

// MARK: - MemoryCredentials

/// 只存在内存里的令牌，可以模拟钥匙串拒绝写入。
final class MemoryCredentials: HostingCredentialStore {
    /// 按账号标识存放的令牌。
    private let tokens = Mutex<[UUID: String]>([:])

    /// 不为 nil 时写入失败并抛出这个错误。
    let failure = Mutex<KeychainError?>(nil)

    /// 读出令牌。
    func token(for account: HostingAccount) -> String? {
        tokens.withLock { $0[account.id] }
    }

    /// 写入令牌，或按设置失败。
    func setToken(_ token: String, for account: HostingAccount) throws {
        if let failure = failure.withLock({ $0 }) {
            throw failure
        }

        tokens.withLock { $0[account.id] = token }
    }

    /// 删除令牌。
    func removeToken(for account: HostingAccount) {
        tokens.withLock { $0[account.id] = nil }
    }
}
