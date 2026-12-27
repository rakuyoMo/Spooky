import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - UserProfilesEngine

/// 用户提交身份档案的无头存取引擎：薄转发至 Rust ``FfiUserProfilesEngine``，不依赖 `Observation` 或 AppKit。
@MainActor
public final class UserProfilesEngine {
    /// 持久化键，值为档案数组的 JSON。
    public static let key = UserProfile.key

    /// 底层 Rust 身份档案引擎句柄。
    package let ffi: FfiUserProfilesEngine

    /// 全部已保存的身份档案列表。
    public private(set) var profiles: [UserProfile]

    /// 列表变化回调，供表现层桥接同步。
    public var onChange: (@MainActor ([UserProfile]) -> Void)? = nil

    /// 是否已连接到 `CoreEngine` 事件总线。
    private let hasEventBus: Bool

    /// 标记当前 FFI 调用过程中是否已收到总线推送的事件。
    private var receivedBusEvent = false

    /// 异步事件流续体表。
    private var streamContinuations: [UUID: AsyncStream<[UserProfile]>.Continuation] = [:]

    /// 独立构造用户身份档案引擎。
    ///
    /// - Parameter persistence: 持久化端口。
    public init(persistence: any PersistencePort) {
        hasEventBus = false
        ffi = FfiUserProfilesEngine(persistence: PersistencePortBridge(persistence: persistence))
        profiles = ffi.profiles().map(EngineFFI.fromFFI)
    }

    /// 包装核心引擎持有的 ``FfiUserProfilesEngine`` 句柄。
    ///
    /// - Parameter ffi: 底层 Rust 身份档案引擎句柄。
    package init(ffi: FfiUserProfilesEngine) {
        hasEventBus = true
        self.ffi = ffi
        profiles = ffi.profiles().map(EngineFFI.fromFFI)
    }

    /// 订阅档案列表变化事件流。
    public func events() -> AsyncStream<[UserProfile]> {
        let id = UUID()
        let (stream, continuation) = AsyncStream<[UserProfile]>.makeStream()
        streamContinuations[id] = continuation
        continuation.onTermination = { [weak self] _ in
            Task { @MainActor [weak self] in
                self?.streamContinuations.removeValue(forKey: id)
            }
        }
        return stream
    }

    /// 检查目标档案是否与已有档案冲突。
    public func duplicate(of profile: UserProfile) -> UserProfileDuplicate? {
        ffi.duplicateOf(profile: EngineFFI.toFFI(profile)).map(EngineFFI.fromFFI)
    }

    /// 显式新增身份档案并返回规范化结果与持久化处置状态；重复或持久化异常时抛出 ``UserProfileSaveError``。
    @discardableResult
    public func create(_ profile: UserProfile) throws -> ProfileWriteOutcome {
        try performWrite {
            try ffi.create(profile: EngineFFI.toFFI(profile))
        }
    }

    /// 显式编辑既有身份档案（携带打开编辑器时的基准快照），防止过期编辑复活已删记录或覆盖他人更新。
    @discardableResult
    public func update(basedOn expectedBase: UserProfile, _ profile: UserProfile) throws -> ProfileWriteOutcome {
        try performWrite {
            try ffi.update(
                expectedBase: EngineFFI.toFFI(expectedBase),
                profile: EngineFFI.toFFI(profile)
            )
        }
    }

    /// 保存档案并返回规范化结果与持久化处置状态；重复或持久化异常时抛出 ``UserProfileSaveError``。
    @discardableResult
    public func save(_ profile: UserProfile) throws -> ProfileWriteOutcome {
        try performWrite {
            try ffi.save(profile: EngineFFI.toFFI(profile))
        }
    }

    /// 执行底层写操作并在无事件总线或未收到总线事件时同步本地列表。
    private func performWrite(
        _ action: () throws -> FfiProfileWriteOutcome
    ) throws -> ProfileWriteOutcome {
        receivedBusEvent = false

        let outcome: FfiProfileWriteOutcome

        do {
            outcome = try action()
        } catch let error as FfiUserProfileError {
            if !hasEventBus || !receivedBusEvent {
                syncIfChanged()
            }

            throw EngineFFI.fromFFI(error)
        }

        if !hasEventBus || !receivedBusEvent {
            syncAndNotify()
        }

        return EngineFFI.fromFFI(outcome)
    }

    /// 删除指定标识的身份档案并返回持久化处置状态；持久化异常时抛出 ``UserProfileSaveError``。
    @discardableResult
    public func delete(_ id: UserProfile.ID) throws -> PersistenceDisposition {
        try performDelete {
            try ffi.delete(id: id.uuidString)
        }
    }

    /// 基于确认删除时冻结的身份档案快照执行删除；并发修改或已删时抛出 ``UserProfileSaveError/conflict``。
    @discardableResult
    public func delete(_ expectedBase: UserProfile) throws -> PersistenceDisposition {
        try performDelete {
            try ffi.deleteProfile(expectedBase: EngineFFI.toFFI(expectedBase))
        }
    }

    /// 执行底层删除操作并在无事件总线或未收到总线事件时同步本地列表。
    private func performDelete(
        _ action: () throws -> FfiPersistenceDisposition
    ) throws -> PersistenceDisposition {
        receivedBusEvent = false

        let disposition: FfiPersistenceDisposition

        do {
            disposition = try action()
        } catch let error as FfiUserProfileError {
            if !hasEventBus || !receivedBusEvent {
                syncIfChanged()
            }

            throw EngineFFI.fromFFI(error)
        }

        if !hasEventBus || !receivedBusEvent {
            syncAndNotify()
        }

        return EngineFFI.fromFFI(disposition)
    }

    /// 从持久化端口重新加载身份档案列表。
    @discardableResult
    public func reload() -> [UserProfile] {
        receivedBusEvent = false
        let reloaded = ffi.reload().map(EngineFFI.fromFFI)

        if !hasEventBus || !receivedBusEvent {
            profiles = reloaded
            notify()
        }

        return profiles
    }

    /// 显式关闭并结束所有事件流。
    public func close() {
        for continuation in streamContinuations.values {
            continuation.finish()
        }

        streamContinuations.removeAll()
    }

    /// 接收事件总线推送的档案变更事件并同步最新列表。
    package func handleBusChanged() {
        receivedBusEvent = true
        syncAndNotify()
    }

    /// 从 FFI 同步最新档案列表，仅在列表确有变化时广播通知。
    private func syncIfChanged() {
        let latest = ffi.profiles().map(EngineFFI.fromFFI)

        if latest != profiles {
            profiles = latest
            notify()
        }
    }

    /// 从 FFI 同步最新档案列表并通知监听方。
    private func syncAndNotify() {
        profiles = ffi.profiles().map(EngineFFI.fromFFI)
        notify()
    }

    /// 广播档案变化。
    private func notify() {
        let snapshot = profiles
        onChange?(snapshot)

        for continuation in streamContinuations.values {
            continuation.yield(snapshot)
        }
    }
}
