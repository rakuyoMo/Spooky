import Foundation
import Observation
import SpookyDomain
import SpookyServices
import SwiftUI

// MARK: - AppSettingsStore

/// 跨平台核心配置与引擎持久化偏好的 `@MainActor @Observable` 桥接层：
/// 统一经 `EngineSettingsStore` 与 `PersistencePort` 读写跨平台配置，替代 UI 层对跨平台键的 `@AppStorage` 直写。
@MainActor
@Observable
final class AppSettingsStore {
    /// 供独立渲染单视图的单元测试回退使用的内存态设置桥接。
    static let fallback = AppSettingsStore(
        settings: EngineSettingsStore(persistence: InMemoryPersistence())
    )

    /// 底层无头核心运行配置存储。
    @ObservationIgnored
    let settings: EngineSettingsStore

    /// 当前最新的核心运行配置快照。
    private(set) var current: EngineSettings

    /// 单调递增的修订号，确保通过 `PersistencePort` 写入的非快照跨平台键同样触发 SwiftUI 与 AppKit 观察刷新。
    private(set) var revision: UInt64 = 0

    /// 底层持久化端口。
    var persistence: any PersistencePort {
        settings.persistence
    }

    /// 核心运行配置存储的变更订阅句柄。
    @ObservationIgnored
    private var subscriptionID: UUID? = nil

    /// 绑定一个核心运行配置存储并立即订阅后续变更。
    ///
    /// - Parameter settings: 无头核心运行配置存储。
    init(settings: EngineSettingsStore) {
        self.settings = settings
        current = settings.current

        subscriptionID = settings.subscribe { [weak self] latest in
            guard let self else {
                return
            }

            current = latest
            revision &+= 1
        }
    }

    /// 释放时注销核心运行配置变更订阅。
    isolated deinit {
        if let subscriptionID {
            settings.unsubscribe(subscriptionID)
        }
    }

    /// 从底层存储重新加载配置快照并递增修订号以驱动全部观察者刷新（若订阅回调已递增则不重复递增）。
    func reload() {
        let before = revision
        current = settings.reload()

        if revision == before {
            revision &+= 1
        }
    }

    /// 生成指定可写属性的 SwiftUI `Binding`。
    func binding<Value>(_ keyPath: ReferenceWritableKeyPath<AppSettingsStore, Value>) -> Binding<Value> {
        Binding(
            get: { self[keyPath: keyPath] },
            set: { self[keyPath: keyPath] = $0 }
        )
    }

    /// 查询指定服务器或块丢弃高风险确认开关是否处于启用状态。
    func isConfirmationEnabled(_ kind: ServerConfirmationKind) -> Bool {
        _ = revision
        return current.isConfirmationEnabled(kind)
    }

    /// 更新指定服务器或块丢弃高风险确认开关。
    func setConfirmation(_ kind: ServerConfirmationKind, enabled: Bool) {
        settings.setConfirmation(kind, enabled: enabled)
        syncSnapshot()
    }

    /// 生成指定确认开关的 SwiftUI `Binding`。
    func confirmationBinding(_ kind: ServerConfirmationKind) -> Binding<Bool> {
        Binding(
            get: { self.isConfirmationEnabled(kind) },
            set: { self.setConfirmation(kind, enabled: $0) }
        )
    }

    // MARK: 内部辅助

    /// 写入核心配置后同步最新快照与修订号；若 `settings` 订阅回调已同步过最新快照则不二次递增修订号。
    package func syncSnapshot() {
        let latest = settings.current

        guard latest != current else {
            return
        }

        current = latest
        revision &+= 1
    }

    /// 直接写入非快照跨平台键值后递增修订号以触发观察者刷新。
    package func bumpRevision() {
        revision &+= 1
    }
}

// MARK: - AppSettingsEnvironmentKey

/// 跨平台配置桥接的 SwiftUI 环境键。
private struct AppSettingsEnvironmentKey: EnvironmentKey {
    /// 未显式注入环境时返回 `nil`，读取时在主线程回退内存态桥接。
    static let defaultValue: AppSettingsStore? = nil
}

extension EnvironmentValues {
    /// 当前应用或窗口共享的跨平台配置桥接；未显式注入时回退内存态实例。
    var appSettings: AppSettingsStore {
        get {
            if let existing = self[AppSettingsEnvironmentKey.self] {
                return existing
            }

            return MainActor.assumeIsolated { .fallback }
        }
        set { self[AppSettingsEnvironmentKey.self] = newValue }
    }
}
