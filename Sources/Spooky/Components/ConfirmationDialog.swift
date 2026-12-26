import SpookyDomain
import SwiftUI

// MARK: - ConfirmationDialog

/// 对话框骨架的确认版：只有头部与底栏，内容区最多一个勾选框。
///
/// 勾选框左缘对齐对齐线，下方留 20 pt；它的状态交给每个按钮的动作，由动作决定是否生效。
/// 每个按钮都先关闭对话框，再执行各自的动作。
struct ConfirmationDialog: View {
    /// 标题，是一个名词短语。
    let title: String

    /// 写明影响范围的说明。
    let message: String

    /// 主按钮的标题，写出要执行的动作。
    let submitTitle: String

    /// 取消按钮的标题。
    let cancelTitle: String

    /// 备选按钮的标题与动作；为 nil 时用普通底栏。
    let alternate: (title: String, action: (_ checked: Bool) -> Void)?

    /// 内容区勾选框的标题；为 nil 时没有勾选框。
    let checkbox: String?

    /// 勾选框能否勾选；不能时置灰，交给各按钮动作的状态总是没勾上。
    let isCheckboxEnabled: Bool

    /// 底栏左下角帮助按钮打开的官网文章；为 nil 时没有帮助按钮。
    let helpArticle: HelpArticle?

    /// 关闭对话框。
    let close: () -> Void

    /// 取消后执行，此时对话框已经关闭；参数是勾选框是否勾上。
    let cancel: (_ checked: Bool) -> Void

    /// 选了主按钮后执行，此时对话框已经关闭；参数是勾选框是否勾上。
    let submit: (_ checked: Bool) -> Void

    /// 可选的高风险确认项；当调用方未提供自定义关闭回调时，勾选后经环境中的 `appSettings` 关闭。
    let suppression: ServerConfirmationKind?

    /// 当前窗口或应用共享的跨平台配置桥接。
    @Environment(\.appSettings)
    private var appSettings

    /// 是否勾上了内容区的勾选框。
    @State
    private var checked = false

    /// 标题、说明与底栏，以及可选的勾选框。
    var body: some View {
        DialogLayout(
            title: title,
            message: message,
            submitTitle: submitTitle,
            cancelTitle: cancelTitle,
            alternate: alternate.map { alternate in
                (title: alternate.title, action: { choose(alternate.action) })
            },
            helpArticle: helpArticle,
            cancel: { choose(cancel) },
            submit: {
                if checked, let suppression {
                    appSettings.setConfirmation(suppression, enabled: false)
                }

                choose(submit)
            }
        ) {
            if let checkbox {
                Toggle(checkbox, isOn: $checked)
                    .disabled(!isCheckboxEnabled)
                    .padding(.leading, DialogMetrics.alignment)
                    .padding(.bottom, 20)
            }
        }
    }

    /// 创建确认对话框。
    ///
    /// - Parameters:
    ///   - title: 标题。
    ///   - message: 说明。
    ///   - submitTitle: 主按钮的标题。
    ///   - cancelTitle: 取消按钮的标题。
    ///   - alternate: 备选按钮的标题与动作，动作的参数是勾选框是否勾上。
    ///   - checkbox: 内容区勾选框的标题。
    ///   - isCheckboxEnabled: 勾选框能否勾选。
    ///   - helpArticle: 帮助按钮打开的官网文章；为 nil 时没有帮助按钮。
    ///   - close: 关闭对话框。
    ///   - cancel: 取消后执行。
    ///   - submit: 选了主按钮后执行。
    init(
        title: String,
        message: String,
        submitTitle: String,
        cancelTitle: String = AppLocalization.text("action.cancel"),
        alternate: (title: String, action: (_ checked: Bool) -> Void)? = nil,
        checkbox: String? = nil,
        isCheckboxEnabled: Bool = true,
        helpArticle: HelpArticle? = nil,
        suppression: ServerConfirmationKind? = nil,
        close: @escaping () -> Void,
        cancel: @escaping (_ checked: Bool) -> Void = { _ in },
        submit: @escaping (_ checked: Bool) -> Void
    ) {
        self.title = title
        self.message = message
        self.submitTitle = submitTitle
        self.cancelTitle = cancelTitle
        self.alternate = alternate
        self.checkbox = checkbox
        self.isCheckboxEnabled = isCheckboxEnabled
        self.helpArticle = helpArticle
        self.suppression = suppression
        self.close = close
        self.cancel = cancel
        self.submit = submit
    }

    /// 呈现会话请求的确认：请求带着可以关掉的确认项时，内容区是 “Do not ask me again”，勾上并确认后关掉这项确认。
    ///
    /// - Parameters:
    ///   - request: 会话发来的确认请求。
    ///   - close: 关闭对话框。
    init(request: ConfirmationRequest, close: @escaping () -> Void) {
        self.init(
            title: request.title,
            message: request.message,
            submitTitle: request.submitTitle,
            checkbox: request.suppression.map { _ in AppLocalization.text("dialog.doNotAskAgain") },
            helpArticle: request.helpArticle,
            suppression: request.onSuppress == nil ? request.suppression : nil,
            close: close
        ) { checked in
            if checked {
                request.onSuppress?()
            }

            request.action()
        }
    }
}

// MARK: - Private

extension ConfirmationDialog {
    /// 先关闭对话框，再带着勾选框的状态执行所选按钮的动作；勾选不再提醒且未指定自定义回调时同步关闭跨平台确认项。
    private func choose(_ action: (_ checked: Bool) -> Void) {
        close()
        action(checked)
    }
}
