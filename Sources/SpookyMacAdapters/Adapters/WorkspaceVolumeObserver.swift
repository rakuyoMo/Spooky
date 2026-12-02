import AppKit
import Foundation
import SpookyDomain

// MARK: - WorkspaceVolumeObserver

/// 基于 macOS `NSWorkspace` 卷挂载与卸载通知的 ``VolumeObserverPort`` 实现。
package struct WorkspaceVolumeObserver: VolumeObserverPort {
    /// 持有通知观察者句柄的取消令牌。
    @MainActor
    private final class Token: VolumeObserverToken {
        /// 注册在 `NSWorkspace` 通知中心的观察者句柄列表。
        private var observers: [NSObjectProtocol]

        /// 记录已注册的观察者列表。
        init(observers: [NSObjectProtocol]) {
            self.observers = observers
        }

        /// 停止观察卷变化并移除所有通知监听。
        func stop() {
            for observer in observers {
                NSWorkspace.shared.notificationCenter.removeObserver(observer)
            }

            observers = []
        }
    }

    /// 创建 macOS 卷挂载观察适配器。
    package init() { }

    /// 开始监听系统网络卷挂载与卸载通知。
    @MainActor
    package func observeVolumeChanges(
        _ onChange: @escaping @MainActor @Sendable () -> Void
    ) -> any VolumeObserverToken {
        let center = NSWorkspace.shared.notificationCenter
        let names = [NSWorkspace.didMountNotification, NSWorkspace.didUnmountNotification]

        let observers = names.map { name in
            center.addObserver(forName: name, object: nil, queue: .main) { _ in
                MainActor.assumeIsolated {
                    onChange()
                }
            }
        }

        return Token(observers: observers)
    }
}
