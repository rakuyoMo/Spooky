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

    /// 保存按钮：已有的原位替换，新的追加到末尾；持久化异常时抛出 ``StorageCollectionError``。
    ///
    /// - Parameter button: 要保存的按钮。
    func save(_ button: CustomToolbarButton) throws {
        defer { buttons = core.buttons }

        do {
            try core.save(button)
        } catch StorageCollectionError.conflict {
            // 已同步最新磁盘按钮列表并将冲突交由本次界面提示，消费旧离线冲突队列以便用户确认后再次保存成功。
            _ = core.reload()
            throw StorageCollectionError.conflict
        }
    }

    /// 删除按钮；放在工具栏里的一份由各窗口随之移除；持久化异常时抛出 ``StorageCollectionError``。
    ///
    /// - Parameter id: 要删除的按钮的标识。
    func remove(_ id: UUID) throws {
        defer { buttons = core.buttons }

        do {
            try core.remove(id)
        } catch StorageCollectionError.conflict {
            _ = core.reload()
            throw StorageCollectionError.conflict
        }
    }

    /// 从持久化端口重新加载按钮列表。
    @discardableResult
    func reload() -> [CustomToolbarButton] {
        buttons = core.reload()
        return buttons
    }
}
