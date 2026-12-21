import AppKit
import Testing

@testable import Spooky

// MARK: - MenuActionTests

/// 菜单动作延后调度：仅在菜单关闭后的常规与模态面板模式执行，避开菜单追踪中的 `.eventTracking`。
@MainActor
struct MenuActionTests {
    /// 菜单追踪期间仅运行 `.eventTracking` 不触发回调；退出追踪后在 `.default` 模式运行一轮时立即触发。
    @Test("eventTracking 模式不触发，随后 default 模式立即触发")
    func defersPastEventTrackingUntilDefaultMode() {
        var callCount = 0

        MenuAction.afterDismissal {
            callCount += 1
        }

        // 菜单追踪阶段只有 `.eventTracking` 在跑，回调必须保持未执行
        Self.runMainRunLoopOnce(in: .eventTracking)

        #expect(callCount == 0)

        // 退出追踪回到 `.default` 模式，回调立即执行一次
        Self.runMainRunLoopOnce(in: .default)

        #expect(callCount == 1)
    }

    /// 在应用级模态窗口的 `.modalPanel` 模式下运行一轮时，回调同样能正常执行。
    @Test("modalPanel 模式下正常触发")
    func runsInModalPanelMode() {
        var callCount = 0

        MenuAction.afterDismissal {
            callCount += 1
        }

        Self.runMainRunLoopOnce(in: .modalPanel)

        #expect(callCount == 1)
    }
}

// MARK: - Private

extension MenuActionTests {
    /// 以指定模式驱动主 RunLoop 完成一轮队列处理后立即停止，不引入延时等待。
    ///
    /// - Parameter mode: 本轮运行的 RunLoop 模式。
    private static func runMainRunLoopOnce(in mode: RunLoop.Mode) {
        let runLoop = CFRunLoopGetMain()
        let rawMode = mode.rawValue as CFString

        CFRunLoopPerformBlock(runLoop, rawMode) {
            CFRunLoopStop(runLoop)
        }

        CFRunLoopRunInMode(CFRunLoopMode(rawMode), .greatestFiniteMagnitude, false)
    }
}
