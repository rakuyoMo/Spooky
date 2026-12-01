import Foundation
import SpookyDomain

// MARK: - Auto Reload

extension RepositorySession {
    /// 本机仓库的文件监听与服务器仓库的轮询发现变化时刷新；Developer 菜单关掉 Auto-Reload Repository 时不刷新，窗口激活与手动刷新照旧。
    ///
    /// - Parameter persistence: 读取开关的持久化端口；省略时使用引擎端口。
    func autoReload(persistence: (any PersistencePort)? = nil) {
        let store = persistence ?? engine.persistence

        guard EngineSettings.load(from: store).autoReloadsRepository else {
            return
        }

        refresh()
    }
}
