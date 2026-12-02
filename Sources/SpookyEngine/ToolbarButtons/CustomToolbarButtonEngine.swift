import Foundation
import SpookyDomain

// MARK: - CustomToolbarButtonEngine

/// 工具栏自定义按钮的无头存取引擎：按钮数组以 JSON 经持久化端口读写，全部仓库窗口共用，不依赖 `Observation`。
@MainActor
public final class CustomToolbarButtonEngine {
    /// 持久化键，值为按钮数组的 JSON。
    public static let key = "customToolbarButtons"

    /// 全部按钮，按添加的先后排列。
    public private(set) var buttons: [CustomToolbarButton]

    /// 读写的持久化端口。
    private let persistence: any PersistencePort

    /// 按钮变更回调，供 `@Observable` 桥接层同步界面。
    public var onChange: (@MainActor ([CustomToolbarButton]) -> Void)? = nil

    /// 从持久化端口读出按钮；内容损坏时视为没有按钮。
    ///
    /// - Parameter persistence: 读写的持久化端口。
    public init(persistence: any PersistencePort) {
        self.persistence = persistence

        buttons = persistence.data(forKey: Self.key)
            .flatMap { try? JSONDecoder().decode([CustomToolbarButton].self, from: $0) } ?? []
    }

    /// 按标识找按钮。
    public func button(_ id: UUID) -> CustomToolbarButton? {
        buttons.first { $0.id == id }
    }

    /// 保存按钮：已有的原位替换，新的追加到末尾。
    public func save(_ button: CustomToolbarButton) {
        if let index = buttons.firstIndex(where: { $0.id == button.id }) {
            buttons[index] = button
        } else {
            buttons.append(button)
        }

        write()
        onChange?(buttons)
    }

    /// 删除按钮。
    public func remove(_ id: UUID) {
        buttons.removeAll { $0.id == id }
        write()
        onChange?(buttons)
    }

    /// 把全部按钮写回持久化端口。
    private func write() {
        if let data = try? JSONEncoder().encode(buttons) {
            persistence.set(data, forKey: Self.key)
        }
    }
}
