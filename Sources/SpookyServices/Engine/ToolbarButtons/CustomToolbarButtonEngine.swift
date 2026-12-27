import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - CustomToolbarButtonEngine

/// 工具栏自定义按钮的无头存取引擎：薄转发至 Rust ``FfiCustomToolbarButtonEngine``，不依赖 `Observation`。
@MainActor
public final class CustomToolbarButtonEngine {
    /// 持久化键，值为按钮数组的 JSON。
    public static let key = "customToolbarButtons"

    /// 底层 Rust 自定义按钮引擎句柄。
    package let ffi: FfiCustomToolbarButtonEngine

    /// 全部按钮，按添加的先后排列。
    public private(set) var buttons: [CustomToolbarButton]

    /// 按钮变更回调，供 `@Observable` 桥接层同步界面。
    public var onChange: (@MainActor ([CustomToolbarButton]) -> Void)? = nil

    /// 是否已连接到 `CoreEngine` 事件总线。
    private let hasEventBus: Bool

    /// 标记当前 FFI 调用过程中是否已收到总线推送的事件。
    private var receivedBusEvent = false

    /// 从持久化端口读出按钮；内容损坏时视为没有按钮。
    ///
    /// - Parameter persistence: 读写的持久化端口。
    public init(persistence: any PersistencePort) {
        hasEventBus = false
        ffi = FfiCustomToolbarButtonEngine(persistence: PersistencePortBridge(persistence: persistence))
        buttons = ffi.buttons().map(EngineFFI.fromFFI)
    }

    /// 包装核心引擎持有的 ``FfiCustomToolbarButtonEngine`` 句柄。
    ///
    /// - Parameter ffi: 底层 Rust 自定义按钮引擎句柄。
    package init(ffi: FfiCustomToolbarButtonEngine) {
        hasEventBus = true
        self.ffi = ffi
        buttons = ffi.buttons().map(EngineFFI.fromFFI)
    }

    /// 按标识找按钮。
    public func button(_ id: UUID) -> CustomToolbarButton? {
        ffi.button(id: id.uuidString).map(EngineFFI.fromFFI)
    }

    /// 显式新增自定义工具栏按钮；持久化异常时抛出 ``StorageCollectionError``。
    @discardableResult
    public func create(_ button: CustomToolbarButton) throws -> PersistenceDisposition {
        try performWrite {
            try ffi.create(button: EngineFFI.toFFI(button))
        }
    }

    /// 显式编辑既有自定义工具栏按钮（携带打开编辑器时的基准快照），防止过期编辑复活已删记录或覆盖他人更新。
    @discardableResult
    public func update(
        basedOn expectedBase: CustomToolbarButton,
        _ button: CustomToolbarButton
    ) throws -> PersistenceDisposition {
        try performWrite {
            try ffi.update(
                expectedBase: EngineFFI.toFFI(expectedBase),
                button: EngineFFI.toFFI(button)
            )
        }
    }

    /// 保存按钮：按当前内存快照推断新增或编辑基准；持久化异常时抛出 ``StorageCollectionError``。
    @discardableResult
    public func save(_ button: CustomToolbarButton) throws -> PersistenceDisposition {
        try performWrite {
            try ffi.save(button: EngineFFI.toFFI(button))
        }
    }

    /// 执行底层写操作并在无事件总线或未收到总线事件时同步按钮列表。
    private func performWrite(
        _ action: () throws -> FfiPersistenceDisposition
    ) throws -> PersistenceDisposition {
        receivedBusEvent = false

        let disposition: FfiPersistenceDisposition

        do {
            disposition = try action()
        } catch let error as FfiStorageCollectionError {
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

    /// 删除按钮；持久化异常时抛出 ``StorageCollectionError``。
    @discardableResult
    public func remove(_ id: UUID) throws -> PersistenceDisposition {
        receivedBusEvent = false

        let disposition: FfiPersistenceDisposition

        do {
            disposition = try ffi.remove(id: id.uuidString)
        } catch let error as FfiStorageCollectionError {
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

    /// 从持久化端口重新加载按钮列表。
    @discardableResult
    public func reload() -> [CustomToolbarButton] {
        receivedBusEvent = false
        let reloaded = ffi.reload().map(EngineFFI.fromFFI)

        if !hasEventBus || !receivedBusEvent {
            buttons = reloaded
            onChange?(buttons)
        }

        return buttons
    }

    /// 接收事件总线推送的按钮变更事件并同步最新列表。
    package func handleBusChanged() {
        receivedBusEvent = true
        syncAndNotify()
    }

    /// 从 FFI 同步按钮列表，仅在列表确有变化时触发变更回调。
    private func syncIfChanged() {
        let latest = ffi.buttons().map(EngineFFI.fromFFI)

        if latest != buttons {
            buttons = latest
            onChange?(buttons)
        }
    }

    /// 从 FFI 同步按钮列表并触发变更回调。
    private func syncAndNotify() {
        buttons = ffi.buttons().map(EngineFFI.fromFFI)
        onChange?(buttons)
    }
}
