import Foundation
import SpookyDomain

// MARK: - EngineSettingsStore

/// 引擎级核心运行配置存储：维护核心配置快照，经 ``PersistencePort`` 持久化，并以显式订阅与异步流通知监听方。
@MainActor
public final class EngineSettingsStore {
    /// 底层持久化端口。
    public let persistence: any PersistencePort

    /// 当前最新的核心运行配置快照。
    public private(set) var current: EngineSettings

    /// 已登记的变更回调，按唯一标识管理取消订阅。
    private var subscribers: [UUID: @MainActor (EngineSettings) -> Void] = [:]

    /// 面向事件流消费者的异步流续体表。
    private var streamContinuations: [UUID: AsyncStream<EngineSettings>.Continuation] = [:]

    /// 基于持久化端口创建配置存储，并加载初始快照。
    ///
    /// - Parameter persistence: 持久化端口。
    public init(persistence: any PersistencePort) {
        self.persistence = persistence
        current = EngineSettings.load(from: persistence)
    }

    /// 从持久化端口重新读取最新快照；仅当值发生变化时通知订阅者。
    @discardableResult
    public func reload() -> EngineSettings {
        let latest = EngineSettings.load(from: persistence)

        if latest != current {
            current = latest
            notifySubscribers()
        }

        return current
    }

    /// 登记配置变更监听，返回用于解除订阅的句柄。
    @discardableResult
    public func subscribe(_ handler: @escaping @MainActor (EngineSettings) -> Void) -> UUID {
        let id = UUID()
        subscribers[id] = handler
        return id
    }

    /// 解除已登记的配置变更监听。
    public func unsubscribe(_ id: UUID) {
        subscribers.removeValue(forKey: id)
    }

    /// 返回按变更推送配置快照的异步事件流，流取消时自动清理订阅。
    public func events() -> AsyncStream<EngineSettings> {
        let id = UUID()
        let (stream, continuation) = AsyncStream<EngineSettings>.makeStream()
        streamContinuations[id] = continuation
        continuation.onTermination = { [weak self] _ in
            Task { @MainActor [weak self] in
                self?.streamContinuations.removeValue(forKey: id)
            }
        }
        return stream
    }

    /// 更新自动获取间隔并通知订阅者。
    public func setAutoFetchInterval(_ interval: Int) {
        persistence.set(interval, forKey: EngineSettingsKey.autoFetchInterval)
        reload()
    }

    /// 更新 “进入仓库视图时获取” 开关并通知订阅者。
    public func setFetchesOnEnter(_ enabled: Bool) {
        persistence.set(enabled, forKey: EngineSettingsKey.fetchOnEnterRepository)
        reload()
    }

    /// 更新指定服务器确认开关并通知订阅者。
    public func setConfirmation(_ kind: ServerConfirmationKind, enabled: Bool) {
        persistence.set(enabled, forKey: kind.key)
        reload()
    }

    /// 写入任意布尔型核心设置并刷新快照。
    public func setBool(_ value: Bool, forKey key: String) {
        persistence.set(value, forKey: key)
        reload()
    }

    /// 写入任意整型核心设置并刷新快照。
    public func setInteger(_ value: Int, forKey key: String) {
        persistence.set(value, forKey: key)
        reload()
    }

    /// 写入任意字符串型核心设置并刷新快照。
    public func setString(_ value: String, forKey key: String) {
        persistence.set(value, forKey: key)
        reload()
    }

    /// 显式关闭配置存储并结束所有事件流。
    public func close() {
        subscribers.removeAll()

        for continuation in streamContinuations.values {
            continuation.finish()
        }

        streamContinuations.removeAll()
    }

    /// 向所有订阅者与异步流派发最新快照。
    private func notifySubscribers() {
        let snapshot = current

        for handler in subscribers.values {
            handler(snapshot)
        }

        for continuation in streamContinuations.values {
            continuation.yield(snapshot)
        }
    }
}
