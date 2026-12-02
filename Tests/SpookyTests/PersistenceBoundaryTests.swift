import Foundation
import SpookyDomain
import Synchronization
import Testing
import TestSupport

@testable import Spooky
@testable import SpookyMacAdapters

// MARK: - PersistenceBoundaryTests

/// 持久化端口、核心运行配置订阅、凭据端口与跨平台位置编码的边界测试：
/// 全程使用内存态端口，不触碰宿主 `UserDefaults` 或系统钥匙串。
@MainActor
struct PersistenceBoundaryTests {
    /// 内存态持久化端口支持全部值类型的读写、类型不匹配返回 nil 与键移除。
    @Test("InMemoryPersistence 全值类型往返与移除")
    func inMemoryPersistenceRoundTrip() {
        let store = InMemoryPersistence()
        let date = Date(timeIntervalSince1970: 1_700_000_123)
        let payload = Data([0x01, 0x02, 0x03])

        store.set(true, forKey: "bool")
        store.set(42, forKey: "int")
        store.set(3.5, forKey: "double")
        store.set("hello", forKey: "string")
        store.set(["a", "b"], forKey: "array")
        store.set(payload, forKey: "data")
        store.set(date, forKey: "date")
        store.set([["K", "V"]], forKey: "pairs")
        store.set(["k": "v"], forKey: "dict")
        store.set(["repo": 2], forKey: "intDict")
        store.set(["repo": 12.5], forKey: "doubleDict")
        store.set(["repo": ["origin": 99.0]], forKey: "nestedDouble")
        store.set(["repo": ["mode": "auto"]], forKey: "nestedString")

        #expect(store.bool(forKey: "bool") ?? false)
        #expect(store.integer(forKey: "int") == 42)
        #expect(store.double(forKey: "double") == 3.5)
        #expect(store.string(forKey: "string") == "hello")
        #expect(store.stringArray(forKey: "array") == ["a", "b"])
        #expect(store.data(forKey: "data") == payload)
        #expect(store.date(forKey: "date") == date)
        #expect(store.stringPairs(forKey: "pairs") == [["K", "V"]])
        #expect(store.stringDictionary(forKey: "dict") == ["k": "v"])
        #expect(store.integerDictionary(forKey: "intDict") == ["repo": 2])
        #expect(store.doubleDictionary(forKey: "doubleDict") == ["repo": 12.5])
        #expect(store.nestedDoubleDictionary(forKey: "nestedDouble") == ["repo": ["origin": 99.0]])
        #expect(store.nestedStringDictionary(forKey: "nestedString") == ["repo": ["mode": "auto"]])

        // 类型不匹配返回 nil，移除后键值清空
        #expect(store.integer(forKey: "string") == nil)
        #expect(store.string(forKey: "int") == nil)

        store.removeObject(forKey: "string")
        #expect(store.string(forKey: "string") == nil)
    }

    /// 核心运行配置通过显式订阅通知自动获取调度器，不依赖 `UserDefaults.didChangeNotification`；
    /// 非法配置值回退默认，重复写入相同值不触发冗余通知。
    @Test("EngineSettingsStore 显式订阅驱动自动获取调度与配置回退")
    func engineSettingsStoreSubscription() {
        let persistence = InMemoryPersistence()

        // 写入非法分页大小与非法自动获取间隔，验证加载时自动回退默认值
        persistence.set(999, forKey: EngineSettingsKey.historyPageSize)
        persistence.set(123, forKey: EngineSettingsKey.autoFetchInterval)

        let engine = SpookyEngine(persistence: persistence, secrets: MemorySecretStore())
        let settings = engine.settings

        #expect(settings.current.historyPageSize == EngineSettings.defaultHistoryPageSize)
        #expect(settings.current.autoFetchInterval == EngineSettings.defaultAutoFetchInterval)
        #expect(settings.current.isConfirmationEnabled(.deletePermanently))

        var notifications = 0
        let token = settings.subscribe { _ in notifications += 1 }
        defer { settings.unsubscribe(token) }

        // 写入有效新值触发一次通知；重复写入相同值不再次触发
        settings.setAutoFetchInterval(300)
        settings.setAutoFetchInterval(300)

        #expect(notifications == 1)
        #expect(settings.current.autoFetchInterval == 300)

        settings.setConfirmation(.deletePermanently, enabled: false)
        #expect(!settings.current.isConfirmationEnabled(.deletePermanently))
        #expect(notifications == 2)

        // 自动获取调度器通过显式订阅即时响应间隔变化
        let session = RepositorySession(engine: engine)
        defer { session.close() }

        var now = Date(timeIntervalSince1970: 1_700_000_000)
        let scheduler = RepositoryAutoFetch(
            session: session,
            settings: settings,
            clock: { now },
            isNetworkAvailable: { true },
            showsRepository: { true }
        )

        scheduler.start()
        defer { scheduler.stop() }

        now = now.addingTimeInterval(5)
        settings.setAutoFetchInterval(600)
        #expect(scheduler.nextCheck == now.addingTimeInterval(RepositoryAutoFetch.initialDelay))

        settings.setAutoFetchInterval(0)
        #expect(scheduler.nextCheck == nil)
    }

    /// 托管账号与 Git 凭据回答器完全运行在内存态持久化与密钥库端口之上，
    /// 账号增删与手动关联保存通过显式回调同步 `TransportRuntime.credentialScopes`。
    @Test("托管账号与凭据作用域经内存端口与显式回调同步")
    func accountsAndCredentialsWithoutUserDefaults() throws {
        let persistence = InMemoryPersistence()
        let secrets = MemorySecretStore()
        let engine = SpookyEngine(persistence: persistence, secrets: secrets)

        engine.credentials.start(transport: engine.transport)
        #expect(engine.transport.credentialScopes.isEmpty)

        // 保存账号写入内存密钥库并经 onChanged 自动同步凭据前缀
        let account = try engine.accounts.save(
            HostingUser(username: "rakuyo", name: "Rakuyo"),
            on: .github,
            authentication: .personalAccessToken,
            token: "ghp_memory_only"
        )

        let service = "com.rakuyo.spooky.hosting." + HostingInstance.github.webURL.absoluteString

        #expect(secrets.password(service: service, account: account.id.uuidString) == "ghp_memory_only")
        #expect(engine.transport.credentialScopes == ["https://github.com"])

        // 写入手动远端关联并显式刷新凭据前缀
        PullRequestAssociations.set(
            PullRequestAssociation(account: account.id),
            for: "https://user@mirror.example.com/org/repo.git",
            in: persistence
        )
        engine.credentials.reload()

        #expect(
            engine.transport.credentialScopes == [
                "https://github.com",
                "https://mirror.example.com/org/repo.git",
            ]
        )

        // 移除账号后清除内存密钥库条目并同步移除凭据前缀
        engine.accounts.remove(account)

        #expect(secrets.password(service: service, account: account.id.uuidString) == nil)
        #expect(engine.transport.credentialScopes.isEmpty)
    }

    /// 仓库位置采用带 `kind` 字段的结构化 JSON 编码，同时兼容旧版字符串与枚举格式，
    /// 且 Windows 盘符不会被误判为远端主机别名；本机与远端路径各自遵守所属平台规则。
    @Test("RepositoryLocation 跨平台编解码与 LocalPath / RemotePosixPath 语义")
    func crossPlatformLocationAndPaths() throws {
        let local = RepositoryLocation.local(path: "/Users/dev/repo")
        let remote = RepositoryLocation.remote(host: "build-box", path: "/srv/work/repo")

        // 编码写出显式 kind 字段，并能无损往返
        let encodedLocal = try JSONEncoder().encode(local)
        let encodedRemote = try JSONEncoder().encode(remote)

        #expect(String(decoding: encodedLocal, as: UTF8.self).contains(#""kind":"local""#))
        #expect(String(decoding: encodedRemote, as: UTF8.self).contains(#""kind":"remote""#))
        #expect(try JSONDecoder().decode(RepositoryLocation.self, from: encodedLocal) == local)
        #expect(try JSONDecoder().decode(RepositoryLocation.self, from: encodedRemote) == remote)

        // 兼容旧版显示路径与 Windows 盘符路径
        let legacyRemote = try JSONDecoder().decode(
            RepositoryLocation.self,
            from: Data(#""build-box:/srv/work/repo""#.utf8)
        )
        let windowsLocal = RepositoryLocation(displayPath: #"C:\Users\dev\Spooky"#)

        #expect(legacyRemote == remote)
        #expect(windowsLocal == .local(path: #"C:\Users\dev\Spooky"#))
        #expect(windowsLocal?.host == nil)

        // 本机路径等价策略与远端纯 POSIX 路径运算
        let upper = LocalPath(#"C:\Repo\App"#)
        let lower = LocalPath(#"c:\repo\app"#)

        #expect(upper.hasDriveRoot)
        #expect(upper.matches(lower, using: .caseInsensitive))
        #expect(!upper.matches(lower, using: .utf8))

        let posix = RemotePosixPath("/srv/work/./repo/../app/")

        #expect(posix.standardized.value == "/srv/work/app")
        #expect(posix.standardized.name == "app")
        #expect(RemotePosixPath("/").parent.value == "/")
    }
}

// MARK: - MemorySecretStore

/// 内存态密钥库替身，验证核心层通过 ``SecretStorePort`` 存取令牌而不触碰宿主钥匙串。
private final class MemorySecretStore: SecretStorePort, Sendable {
    /// 按服务名与账户名存储的凭据表。
    private let items = Mutex<[String: [String: String]]>([:])

    /// 读取指定服务与账户对应的凭据。
    func password(service: String, account: String) -> String? {
        items.withLock { $0[service]?[account] }
    }

    /// 存入或替换指定服务与账户对应的凭据。
    func setPassword(_ password: String, service: String, account: String) throws {
        items.withLock { $0[service, default: [:]][account] = password }
    }

    /// 删除指定服务与账户对应的凭据。
    func removePassword(service: String, account: String) {
        items.withLock {
            $0[service]?.removeValue(forKey: account)

            if $0[service]?.isEmpty ?? false {
                $0.removeValue(forKey: service)
            }
        }
    }

    /// 将源服务下的全部条目迁移到目标服务名。
    func moveItems(fromService source: String, toService destination: String) {
        items.withLock { storage in
            guard let moved = storage.removeValue(forKey: source) else {
                return
            }

            var target = storage[destination] ?? [:]

            for (account, secret) in moved {
                target[account] = secret
            }

            storage[destination] = target
        }
    }
}
