import SpookyDomain

// MARK: - ConfirmationRequest

/// 会话请窗口确认的一次操作：携带与语言无关的结构化确认描述符，由表现层渲染标题、说明与主按钮。
struct ConfirmationRequest {
    /// 结构化确认描述符。
    let prompt: ConfirmationPrompt

    /// 内容区 “Do not ask me again” 对应的确认项，勾选并确认后关掉它；为 nil 时没有这个勾选框。
    var suppression: ServerConfirmationKind? = nil

    /// 勾选不再提醒并确认时执行的持久化抑制回调；未提供时由表现层按 `suppression` 写入。
    var onSuppress: (() -> Void)? = nil

    /// 底栏左下角帮助按钮打开的官网文章；为 nil 时没有帮助按钮。
    var helpArticle: HelpArticle? = nil

    /// 确认后执行，此时对话框已经关闭。
    let action: () -> Void
}
