import AppKit
import SpookyDomain
import SwiftUI

// MARK: - GitErrorDialog

/// Git 错误框：骨架的错误版，挂在仓库窗口上，窗口可以拉大。
///
/// 头部是系统的警告图标、错误标题，说明是原因与恢复步骤，空一行后是类别与仓库位置；
/// Git 原文在默认展开的 “Git Error Message” 区里，随窗口拉大而变大。
/// 底栏只有 Close，打开仓库失败时 Close 左侧另有 Choose Another Folder…。
///
/// 自定义按钮的脚本经 `spooky dialog` 也用它显示结果：头部是应用图标，标题、说明与原文区里的内容都由脚本给出；
/// 没有内容时没有原文区，窗口不能拉大。
struct GitErrorDialog: View {
    /// 标题。
    let title: String

    /// 标题下方的说明。
    let message: String

    /// 头部图标；为 nil 时是应用图标。
    let icon: NSImage?

    /// 原文区开关的文字。
    let detailsTitle: String

    /// 原文区里的文字；为空时没有原文区。
    let details: String

    /// 关掉对话框。
    let close: () -> Void

    /// 打开仓库失败时重新选择，对话框已经关掉；为 nil 时底栏只有 Close。
    let chooseAnother: (() -> Void)?

    /// 头部、默认展开的原文区与底栏。
    var body: some View {
        DialogLayout(
            title: title,
            message: message,
            icon: icon,
            submitTitle: AppLocalization.text("action.close"),
            alternate: chooseAnother.map { choose in
                (AppLocalization.text("action.chooseAnother"), {
                    close()
                    choose()
                })
            },
            optionsTitle: detailsTitle,
            optionsExpanded: true,
            resizable: !details.isEmpty,
            cancel: nil,
            submit: close,
            options: detailsArea
        )
    }
}

// MARK: - Failure

extension GitErrorDialog {
    /// 报告错误：系统的警告图标，说明之后空一行写出类别与仓库位置，原文区是 Git 原文。
    ///
    /// - Parameters:
    ///   - failure: 要报告的错误。
    ///   - close: 关掉对话框。
    ///   - chooseAnother: 打开仓库失败时重新选择；为 nil 时底栏只有 Close。
    init(
        failure: AppFailure,
        close: @escaping () -> Void,
        chooseAnother: (() -> Void)?
    ) {
        self.init(
            title: failure.title,
            message: failure.message + "\n\n" + failure.context,
            icon: NSImage(named: NSImage.cautionName),
            detailsTitle: AppLocalization.text("error.gitMessage"),
            details: failure.details,
            close: close,
            chooseAnother: chooseAnother
        )
    }

    /// 报告核心层的结构化错误：先经本地化器渲染再复用错误框展示。
    init(
        failure: CoreFailure,
        close: @escaping () -> Void,
        chooseAnother: (() -> Void)?
    ) {
        self.init(
            failure: FailureLocalizer.localize(failure),
            close: close,
            chooseAnother: chooseAnother
        )
    }
}

// MARK: - Private

extension GitErrorDialog {
    /// 原文区；没有原文时为 nil，对话框里没有原文区。
    private var detailsArea: (() -> GitErrorDetails)? {
        guard !details.isEmpty else {
            return nil
        }

        return { [details] in
            GitErrorDetails(text: details)
        }
    }
}

// MARK: - GitErrorDetails

/// 原文区：首选高 175，四周各留 20，中间是原文；1 pt 的边框是露在原文四周的边框色。
private struct GitErrorDetails: View {
    /// 原文。
    let text: String

    /// 带边框、随对话框变高的原文。
    var body: some View {
        GitErrorText(text: text)
            .frame(minHeight: 135, idealHeight: 135, maxHeight: .infinity)
            .padding(1)
            .background(AppPalette.color("general_border_color"))
            .padding(20)
    }
}

// MARK: - GitErrorText

/// Git 原文：可以滚动与选中的次要色文字，用用户的默认等宽字体、11 pt；底色是控件背景色；外面一圈 1 pt 的边框由调用方画。
private struct GitErrorText: NSViewRepresentable {
    /// 原文。
    let text: String

    /// 只读、可选中的纯文本视图，宽度随滚动区，长行折行；文字四周离边框 4 pt。
    func makeNSView(context _: Context) -> NSScrollView {
        let scroll = NSTextView.scrollableTextView()
        scroll.borderType = .noBorder
        scroll.backgroundColor = .controlBackgroundColor

        guard let textView = scroll.documentView as? NSTextView else {
            return scroll
        }

        textView.isEditable = false
        textView.isSelectable = true
        textView.isRichText = false
        textView.font = .userFixedPitchFont(ofSize: 11) ?? .monospacedSystemFont(ofSize: 11, weight: .regular)
        textView.textColor = .secondaryLabelColor
        textView.backgroundColor = .controlBackgroundColor

        // 文字到边框的 4 pt 全由文字容器的边距给出，去掉文字容器默认在行首行尾留的空白
        textView.textContainerInset = NSSize(width: 4, height: 4)
        textView.textContainer?.lineFragmentPadding = 0

        textView.string = text
        textView.setAccessibilityLabel(AppLocalization.text("error.details"))

        return scroll
    }

    /// 原文变了才重写，免得冲掉已有的选中。
    func updateNSView(_ scroll: NSScrollView, context _: Context) {
        guard let textView = scroll.documentView as? NSTextView, textView.string != text else {
            return
        }

        textView.string = text
    }
}
