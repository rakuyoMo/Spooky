import AppKit
import ApplicationServices
import SpookyDomain
import SpookyServices
import SwiftUI
import Testing
import TestSupport

@testable import Spooky
@testable import SpookyMacAdapters

// MARK: - ConfirmationDialogTests

/// 确认对话框与仓库窗口挂出的 sheet：会话的确认与 Git 错误框挂成对话框，空提交的确认与提交信息含注释的询问挂成系统提示框；
/// “Do not ask me again” 在内容区、对齐 120 pt 的对齐线，只在确认时生效；空提交的 “Do not show this warning again” 选哪个按钮都生效。
///
/// 读勾选框与按钮的一项经辅助功能接口读本进程的窗口，进程没有辅助功能权限时跳过。
@MainActor
struct ConfirmationDialogTests {

    /// 带可以关掉的确认项时内容区是 “Do not ask me again”，左缘在对齐线；勾上后取消只关闭对话框，确认项保持打开，
    /// 勾上并确认后关掉这项确认，再执行操作；没有可以关掉的确认项时没有勾选框。
    @Test("勾选不再提醒后取消或确认", .enabled(if: AXIsProcessTrusted(), "需要辅助功能权限"))
    func suppression() async throws {
        let confirmation = ServerConfirmation.deletePermanently
        let appSettings = AppSettingsStore(
            settings: EngineSettingsStore(persistence: InMemoryPersistence())
        )

        var performed = 0
        var closed = 0
        let checkbox = AppLocalization.text("dialog.doNotAskAgain")

        let dialog = ConfirmationDialog(
            request: Self.request(suppression: confirmation) { performed += 1 },
            close: { closed += 1 }
        )
        .environment(\.appSettings, appSettings)

        // 勾上后取消
        _ = await AccessibilityProbe.elements(
            pressing: [checkbox, AppLocalization.text("action.cancel")],
            until: { _ in closed > 0 }
        ) {
            dialog
        }

        #expect(performed == 0)
        #expect(appSettings.isConfirmationEnabled(confirmation))

        // 勾上后确认
        let elements = await AccessibilityProbe.elements(
            pressing: [checkbox, AppLocalization.text("working.discard")],
            until: { _ in performed > 0 }
        ) {
            dialog
        }

        let box = try #require(elements.first { $0.role == "AXCheckBox" && $0.name == checkbox })

        #expect(abs(box.frame.minX - DialogMetrics.alignment) <= 2)
        #expect(performed == 1)
        #expect(closed == 2)
        #expect(!appSettings.isConfirmationEnabled(confirmation))

        #expect(ConfirmationDialog(request: Self.request(suppression: nil) { }) { }.checkbox == nil)
    }
}

// MARK: - Helpers

extension ConfirmationDialogTests {
    /// 丢弃文件的确认请求。
    ///
    /// - Parameters:
    ///   - suppression: 可以关掉的确认项。
    ///   - action: 确认后执行的操作。
    private static func request(
        suppression: ServerConfirmation?,
        action: @escaping () -> Void
    ) -> ConfirmationRequest {
        ConfirmationRequest(
            prompt: .discardChanges(
                all: false,
                paths: ["a.txt"],
                location: .local(path: "/tmp/repo"),
                removal: .trash
            ),
            suppression: suppression,
            action: action
        )
    }

}
