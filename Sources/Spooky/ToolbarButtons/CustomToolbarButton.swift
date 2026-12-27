import Foundation
import Observation
import SpookyDomain
import SpookyServices

// MARK: - CustomToolbarButtonStore

/// 自定义工具栏按钮的 `@Observable` UI 桥接层：将持久化与增删改逻辑委托给无头 ``CustomToolbarButtonEngine``。
@MainActor
@Observable
final class CustomToolbarButtonStore {
    /// 偏好键，值为按钮数组的 JSON。
    static let key = CustomToolbarButtonEngine.key

    /// 全部按钮，按添加的先后；自定义工具栏的面板按这个顺序列出。
    private(set) var buttons: [CustomToolbarButton]

    /// 按钮写操作返回持久化处置结果后的同步回调，供应用引擎刷新待保存状态。
    @ObservationIgnored
    var onPersistenceDisposition: (@MainActor (PersistenceDisposition) -> Void)? = nil

    /// 底层无头引擎。
    @ObservationIgnored
    private let core: CustomToolbarButtonEngine

    /// 从持久化端口读出按钮；内容损坏时视为没有按钮。
    ///
    /// - Parameter persistence: 读写的持久化端口，测试可注入内存实现或独立域。
    convenience init(persistence: any PersistencePort) {
        self.init(core: CustomToolbarButtonEngine(persistence: persistence))
    }

    /// 绑定一个无头自定义按钮引擎实例。
    ///
    /// - Parameter core: 无头自定义按钮引擎。
    init(core: CustomToolbarButtonEngine) {
        self.core = core
        buttons = core.buttons

        core.onChange = { [weak self] updated in
            self?.buttons = updated
        }
    }

    /// 按标识找按钮。
    ///
    /// - Parameter id: 按钮的标识。
    /// - Returns: 找到的按钮；已删除时为 nil。
    func button(_ id: UUID) -> CustomToolbarButton? {
        core.button(id)
    }

    /// 显式新增自定义工具栏按钮；持久化异常时抛出 ``StorageCollectionError``。
    ///
    /// - Parameter button: 要新增的按钮。
    /// - Returns: 本次新增的持久化处置结果。
    @discardableResult
    func create(_ button: CustomToolbarButton) throws -> PersistenceDisposition {
        try performWrite { try core.create(button) }
    }

    /// 显式编辑既有自定义工具栏按钮（携带打开编辑框时的基准快照），防止过期编辑复活已删记录或覆盖他人更新。
    ///
    /// - Parameters:
    ///   - expectedBase: 打开编辑框时冻结的原始按钮快照。
    ///   - button: 编辑后的目标按钮。
    /// - Returns: 本次更新的持久化处置结果。
    @discardableResult
    func update(
        basedOn expectedBase: CustomToolbarButton,
        _ button: CustomToolbarButton
    ) throws -> PersistenceDisposition {
        try performWrite { try core.update(basedOn: expectedBase, button) }
    }

    /// 保存按钮：按当前内存快照推断新增或编辑基准；持久化异常时抛出 ``StorageCollectionError``。
    ///
    /// - Parameter button: 要保存的按钮。
    /// - Returns: 本次保存的持久化处置结果。
    @discardableResult
    func save(_ button: CustomToolbarButton) throws -> PersistenceDisposition {
        try performWrite { try core.save(button) }
    }

    /// 执行工具栏按钮写操作并在冲突时重载磁盘最新列表。
    private func performWrite(
        _ action: () throws -> PersistenceDisposition
    ) throws -> PersistenceDisposition {
        defer { buttons = core.buttons }

        do {
            let disposition = try action()
            onPersistenceDisposition?(disposition)
            return disposition
        } catch StorageCollectionError.conflict {
            // 已同步最新磁盘按钮列表并将冲突交由本次界面提示，消费旧离线冲突队列以便用户确认后再次操作。
            _ = core.reload()
            throw StorageCollectionError.conflict
        }
    }

    /// 删除按钮；放在工具栏里的一份由各窗口随之移除；持久化异常时抛出 ``StorageCollectionError``。
    ///
    /// - Parameter id: 要删除的按钮的标识。
    /// - Returns: 本次删除的持久化处置结果。
    @discardableResult
    func remove(_ id: UUID) throws -> PersistenceDisposition {
        try performWrite { try core.remove(id) }
    }

    /// 基于确认弹窗冻结的按钮快照执行删除；并发修改或已删时抛出 ``StorageCollectionError/conflict``。
    ///
    /// - Parameter button: 确认删除时冻结的按钮快照。
    /// - Returns: 本次删除的持久化处置结果。
    @discardableResult
    func remove(_ button: CustomToolbarButton) throws -> PersistenceDisposition {
        try performWrite { try core.remove(button) }
    }

    /// 从持久化端口重新加载按钮列表。
    @discardableResult
    func reload() -> [CustomToolbarButton] {
        buttons = core.reload()
        return buttons
    }
}
