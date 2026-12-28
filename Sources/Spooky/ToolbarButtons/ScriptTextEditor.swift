import AppKit
import SwiftUI

// MARK: - ScriptTextEditor

/// 输入脚本的多行文本框：12 pt 等宽字体，引号、破折号与文本替换都不自动改写，交给解释器的就是输入的字符。
struct ScriptTextEditor: NSViewRepresentable {
    /// 脚本的内容。
    @Binding
    var text: String

    /// 辅助功能读出的名称。
    let label: String

    /// 创建与视图同生命周期的协调器。
    func makeCoordinator() -> Coordinator {
        Coordinator(text: $text)
    }

    /// 可以纵向滚动、按宽度折行的文本视图。
    func makeNSView(context: Context) -> NSScrollView {
        let scrollView = NSTextView.scrollableTextView()
        scrollView.borderType = .noBorder

        guard let textView = scrollView.documentView as? NSTextView else {
            return scrollView
        }

        textView.delegate = context.coordinator
        textView.isRichText = false
        textView.allowsUndo = true
        textView.font = .monospacedSystemFont(ofSize: 12, weight: .regular)

        // 系统默认打开智能引号等改写，脚本里的 " 会被换成弯引号
        textView.isAutomaticQuoteSubstitutionEnabled = false
        textView.isAutomaticDashSubstitutionEnabled = false
        textView.isAutomaticTextReplacementEnabled = false
        textView.isAutomaticSpellingCorrectionEnabled = false
        textView.isContinuousSpellCheckingEnabled = false

        textView.textContainerInset = NSSize(width: 2, height: 4)
        textView.string = text
        textView.setAccessibilityLabel(label)

        return scrollView
    }

    /// 组字期间保留未上屏预编辑，仅在外部改写或非组字态内容不一致时重设。
    func updateNSView(_ scrollView: NSScrollView, context: Context) {
        let coordinator = context.coordinator
        coordinator.text = $text

        guard !coordinator.isSyncingToBinding, let textView = scrollView.documentView as? NSTextView else {
            return
        }

        let externalChange = text != coordinator.committedText

        guard externalChange || (!textView.hasMarkedText() && textView.string != text) else {
            return
        }

        coordinator.isUpdatingProgrammatically = true
        defer { coordinator.isUpdatingProgrammatically = false }

        coordinator.committedText = text

        if textView.hasMarkedText() {
            textView.inputContext?.discardMarkedText()
            textView.unmarkText()
        }

        if textView.string != text {
            textView.string = text
        }
    }
}

// MARK: ScriptTextEditor.Coordinator

extension ScriptTextEditor {
    /// 把输入写回绑定。
    final class Coordinator: NSObject, NSTextViewDelegate {
        /// 脚本内容的绑定，随视图更新。
        var text: Binding<String>

        /// 最近一次已上屏并同步到绑定的文字，用于区分外部改写与输入法预编辑差异。
        var committedText: String

        /// 程序主动同步文本视图内容时置位，屏蔽重入代理回调写回绑定。
        var isUpdatingProgrammatically = false

        /// 正在把用户输入写回 SwiftUI 绑定时置位，屏蔽变更前通知触发的同步重入刷新覆盖当前输入。
        var isSyncingToBinding = false

        /// 以脚本内容的绑定创建协调器。
        ///
        /// - Parameter text: 脚本内容的绑定。
        init(text: Binding<String>) {
            self.text = text
            committedText = text.wrappedValue
        }

        /// 输入后写回绑定；输入法组字期间与程序主动同步期间不写回。
        func textDidChange(_ notification: Notification) {
            guard
                !isUpdatingProgrammatically,
                let textView = notification.object as? NSTextView,
                !textView.hasMarkedText()
            else {
                return
            }

            let updated = textView.string
            committedText = updated
            isSyncingToBinding = true
            text.wrappedValue = updated
            isSyncingToBinding = false
        }
    }
}
