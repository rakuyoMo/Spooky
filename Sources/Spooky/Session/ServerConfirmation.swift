import Foundation
import SpookyDomain

// MARK: - ServerConfirmation

/// 服务器仓库删除或覆盖确认项的别名，指向领域层 ``ServerConfirmationKind``。
typealias ServerConfirmation = ServerConfirmationKind

// MARK: - Server Confirmation

extension RepositorySession {
    /// 服务器仓库的删除与覆盖先确认，确认对话框里可以勾选不再提醒；这项确认已经关掉时直接执行。
    ///
    /// - Parameters:
    ///   - confirmation: 确认的种类，决定读写哪个偏好。
    ///   - prompt: 结构化确认描述符。
    ///   - helpArticle: 帮助按钮打开的官网文章；为 nil 时没有帮助按钮。
    ///   - action: 确认后执行的操作。
    func confirmOnServer(
        _ confirmation: ServerConfirmationKind,
        prompt: ConfirmationPrompt,
        helpArticle: HelpArticle? = nil,
        action: @escaping () -> Void
    ) {
        guard isConfirmationEnabled(confirmation) else {
            action()
            return
        }

        onConfirm?(ConfirmationRequest(
            prompt: prompt,
            suppression: confirmation,
            onSuppress: { [weak self] in
                self?.disableConfirmation(confirmation)
            },
            helpArticle: helpArticle,
            action: action
        ))
    }

    /// 检查某项确认提示当前是否启用。
    func isConfirmationEnabled(_ confirmation: ServerConfirmationKind) -> Bool {
        engine.persistence.bool(forKey: confirmation.key) ?? true
    }

    /// 关闭某项确认提示并同步更新引擎设置快照。
    func disableConfirmation(_ confirmation: ServerConfirmationKind) {
        engine.settings.setConfirmation(confirmation, enabled: false)
    }
}
