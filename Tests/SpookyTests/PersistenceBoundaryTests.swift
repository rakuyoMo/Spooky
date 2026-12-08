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
