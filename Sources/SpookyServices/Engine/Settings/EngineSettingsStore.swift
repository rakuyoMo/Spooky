import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - EngineSettingsStore

/// 引擎级核心运行配置存储：薄转发至 Rust ``FfiEngineSettingsStore``，并以显式订阅与异步流通知监听方。
@MainActor
public final class EngineSettingsStore {
    /// 底层持久化端口。
    public let persistence: any PersistencePort

    /// 当前最新的核心运行配置快照。
    public private(set) var current: EngineSettings

    /// 底层 Rust 运行配置存储句柄。
    package let ffi: FfiEngineSettingsStore

    /// 已登记的变更回调，按唯一标识管理取消订阅。
    private var subscribers: [UUID: @MainActor (EngineSettings) -> Void] = [:]

    /// 面向事件流消费者的异步流续体表。
    private var streamContinuations: [UUID: AsyncStream<EngineSettings>.Continuation] = [:]

    /// 基于持久化端口创建配置存储，并加载初始快照。
    ///
    /// - Parameter persistence: 持久化端口。
    public init(persistence: any PersistencePort) {
        self.persistence = persistence

        if let fileStore = persistence as? FilePersistenceStore {
            ffi = FfiEngineSettingsStore.withFilePersistence(persistence: fileStore.ffi)
        } else {
            ffi = FfiEngineSettingsStore(persistence: PersistencePortBridge(persistence: persistence))
        }

        current = EngineSettings(ffi: ffi.current())
    }

    /// 包装核心引擎持有的 ``FfiEngineSettingsStore`` 句柄。
    ///
    /// - Parameters:
    ///   - ffi: 底层 Rust 配置存储句柄。
    ///   - persistence: 对应的持久化端口。
    package init(ffi: FfiEngineSettingsStore, persistence: any PersistencePort) {
        self.ffi = ffi
        self.persistence = persistence
        current = EngineSettings(ffi: ffi.current())
    }

    /// 从持久化端口重新读取最新快照；仅当值发生变化时通知订阅者。
    @discardableResult
    public func reload() -> EngineSettings {
        applySnapshot(EngineSettings(ffi: ffi.reload()))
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
        _ = applySnapshot(EngineSettings(ffi: ffi.setAutoFetchInterval(interval: Int64(interval))))
        (persistence as? FilePersistenceStore)?.notifyDidWrite()
    }

    /// 更新 “进入仓库视图时获取” 开关并通知订阅者。
    public func setFetchesOnEnter(_ enabled: Bool) {
        _ = applySnapshot(EngineSettings(ffi: ffi.setFetchesOnEnter(enabled: enabled)))
        (persistence as? FilePersistenceStore)?.notifyDidWrite()
    }

    /// 更新指定服务器确认开关并通知订阅者。
    public func setConfirmation(_ kind: ServerConfirmationKind, enabled: Bool) {
        _ = applySnapshot(
            EngineSettings(ffi: ffi.setConfirmation(kind: kind.ffiValue, enabled: enabled))
        )
        (persistence as? FilePersistenceStore)?.notifyDidWrite()
    }

    /// 写入任意布尔型核心设置并刷新快照。
    public func setBool(_ value: Bool, forKey key: String) {
        _ = applySnapshot(EngineSettings(ffi: ffi.setBool(key: key, value: value)))
        (persistence as? FilePersistenceStore)?.notifyDidWrite()
    }

    /// 写入任意整型核心设置并刷新快照。
    public func setInteger(_ value: Int, forKey key: String) {
        _ = applySnapshot(EngineSettings(ffi: ffi.setInteger(key: key, value: Int64(value))))
        (persistence as? FilePersistenceStore)?.notifyDidWrite()
    }

    /// 写入任意字符串型核心设置并刷新快照。
    public func setString(_ value: String, forKey key: String) {
        _ = applySnapshot(EngineSettings(ffi: ffi.setString(key: key, value: value)))
        (persistence as? FilePersistenceStore)?.notifyDidWrite()
    }

    /// 显式关闭配置存储并结束所有事件流。
    public func close() {
        subscribers.removeAll()

        for continuation in streamContinuations.values {
            continuation.finish()
        }

        streamContinuations.removeAll()
    }

    /// 接收来自事件总线或 FFI 调用返回的最新快照，在有变化时同步更新并通知订阅者。
    @discardableResult
    package func applySnapshot(_ latest: EngineSettings) -> EngineSettings {
        guard latest != current else {
            return current
        }

        current = latest
        notifySubscribers()
        return current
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
