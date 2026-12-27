import AppKit
import SpookyDomain

// MARK: - PendingPersistenceTerminationDecision

/// 应用退出前针对尚未落盘的持久化变更做出的前置判定。
enum PendingPersistenceTerminationDecision: Equatable, Sendable {
    /// 没有待落盘更改，或退出前自动重试冲刷已成功落盘，可直接继续退出。
    case proceed

    /// 退出前自动重试冲刷仍未能落盘，需弹出确认框供用户选择。
    case prompt(outcome: PersistenceFlushOutcome, hasRemainingPendingWrites: Bool)
}

// MARK: - PendingPersistenceTerminationChoice

/// 退出前未落盘变更确认框的用户选择。
enum PendingPersistenceTerminationChoice: Equatable, Sendable {
    /// 再次尝试将挂起更改保存到磁盘。
    case retry

    /// 放弃尚未保存到磁盘的更改并继续退出应用。
    case quitAnyway

    /// 取消退出，留在应用中继续处理。
    case cancel
}

// MARK: - PendingPersistenceTerminationDialog

/// 退出前未落盘变更确认框的标题、说明与按钮文案，便于单测直接核对而不依赖窗口弹窗。
struct PendingPersistenceTerminationDialog: Equatable, Sendable {
    /// 弹窗标题。
    let title: String

    /// 弹窗正文说明。
    let message: String

    /// 是否提供重试按钮（存在未落盘挂起项时为 `true`；冲突项均已重载清空时为 `false`）。
    let offersRetry: Bool

    /// 主按钮：再次尝试保存；无可重试挂起项时为 `nil`。
    let retryTitle: String?

    /// 次按钮：仍要退出。
    let quitAnywayTitle: String

    /// 取消退出按钮。
    let cancelTitle: String
}

// MARK: - SpookyApplicationController + PersistenceTermination

extension SpookyApplicationController {
    /// 构造退出前未落盘变更确认框的本地化标题、正文与按钮文案。
    ///
    /// - Parameters:
    ///   - outcome: 最近一次尝试冲刷待写队列的结果。
    ///   - hasRemainingPendingWrites: 冲刷与冲突重载后是否仍残留未落盘挂起项。
    /// - Returns: 可直接用于界面展示与单测断言的对话框内容模型。
    static func pendingPersistenceTerminationDialog(
        outcome: PersistenceFlushOutcome,
        hasRemainingPendingWrites: Bool = true
    ) -> PendingPersistenceTerminationDialog {
        let messageKey = outcome == .conflicted
            ? "storage.quit.conflictMessage"
            : "storage.quit.message"
        let offersRetry = outcome != .conflicted || hasRemainingPendingWrites

        return PendingPersistenceTerminationDialog(
            title: AppLocalization.text("storage.quit.title"),
            message: AppLocalization.text(messageKey),
            offersRetry: offersRetry,
            retryTitle: offersRetry ? AppLocalization.text("action.retry") : nil,
            quitAnywayTitle: AppLocalization.text("storage.quit.quitAnyway"),
            cancelTitle: AppLocalization.text("action.cancel")
        )
    }

    /// 展示退出前未落盘变更的模态警告框并返回用户选择：
    /// 仍有挂起项时提供三按钮（重试 / 取消 / 仍要退出），冲突重载已清空时以取消退出为默认安全操作。
    static func presentPendingPersistenceTerminationAlert(
        outcome: PersistenceFlushOutcome,
        hasRemainingPendingWrites: Bool
    ) -> PendingPersistenceTerminationChoice {
        let dialog = pendingPersistenceTerminationDialog(
            outcome: outcome,
            hasRemainingPendingWrites: hasRemainingPendingWrites
        )
        let alert = NSAlert()
        alert.alertStyle = .warning
        alert.messageText = dialog.title
        alert.informativeText = dialog.message

        if let retryTitle = dialog.retryTitle {
            alert.addButton(withTitle: retryTitle)
            alert.addButton(withTitle: dialog.cancelTitle)
            alert.addButton(withTitle: dialog.quitAnywayTitle)

            switch alert.runModal() {
            case .alertFirstButtonReturn:
                return .retry

            case .alertThirdButtonReturn:
                return .quitAnyway

            default:
                return .cancel
            }
        }

        alert.addButton(withTitle: dialog.cancelTitle)
        alert.addButton(withTitle: dialog.quitAnywayTitle)

        switch alert.runModal() {
        case .alertSecondButtonReturn:
            return .quitAnyway

        default:
            return .cancel
        }
    }

    /// 退出前检查挂起未落盘写操作：若有挂起操作先自动尝试冲刷一次，冲刷成功直接放行，否则返回提示结果。
    func pendingPersistenceTerminationDecision() -> PendingPersistenceTerminationDecision {
        engine.refreshPendingPersistenceState()

        guard engine.hasPendingPersistenceWrites else {
            return .proceed
        }

        let outcome = engine.retryPendingPersistenceWrites()

        if outcome == .succeeded, !engine.hasPendingPersistenceWrites {
            return .proceed
        }

        return .prompt(
            outcome: outcome,
            hasRemainingPendingWrites: engine.hasPendingPersistenceWrites
        )
    }

    /// 退出前执行未落盘更改确认循环，测试可注入 `prompt` 闭包覆盖系统弹窗。
    ///
    /// - Parameter prompt: 仍存在未落盘更改或刚发生冲突重载时，按结果返回用户选择的闭包。
    /// - Returns: `true` 表示允许继续退出，`false` 表示取消退出。
    func shouldProceedWithTerminationForPendingPersistence(
        prompt: (PersistenceFlushOutcome, Bool) -> PendingPersistenceTerminationChoice
    ) -> Bool {
        while true {
            switch pendingPersistenceTerminationDecision() {
            case .proceed:
                return true

            case .prompt(let outcome, let hasRemainingPendingWrites):
                switch prompt(outcome, hasRemainingPendingWrites) {
                case .retry:
                    if outcome == .conflicted, !hasRemainingPendingWrites {
                        return false
                    }

                    continue

                case .quitAnyway:
                    return true

                case .cancel:
                    return false
                }
            }
        }
    }
}
