import AppKit

// MARK: - MenuAction

/// 菜单动作的调度辅助：等待弹出菜单关闭动画完成后再打开面板或弹窗，避免 `NSPopupMenuWindow` 关闭动画被阻塞产生卡顿与拖影。
@MainActor
enum MenuAction {
    /// 在当前弹出菜单追踪与淡出关闭完成后再执行动作。
    ///
    /// 在 macOS 上，SwiftUI `Picker` 的 `Binding.set` 会在 `NSPopupMenuWindow` 尚处于 `.eventTracking` 淡出中途时同步触发；
    /// 排除 `.eventTracking`、只登记 `.default` 与 `.modalPanel` 模式，可等待菜单追踪与淡出完全结束后再执行，
    /// 同时在普通窗口、sheet 与应用级模态窗口内都能立即运行，无硬编码延时。
    ///
    /// - Parameter action: 菜单关闭后在主线程执行的动作。
    static func afterDismissal(_ action: @escaping @MainActor () -> Void) {
        RunLoop.main.perform(inModes: [.default, .modalPanel]) {
            MainActor.assumeIsolated(action)
        }
    }
}
