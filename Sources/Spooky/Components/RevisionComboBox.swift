import AppKit
import SwiftUI

// MARK: - RevisionComboBox

/// 可以直接输入、也可以从下拉列表选择的版本框；SwiftUI 没有组合框，由 NSComboBox 承担。新建分支、恢复文件、检出版本、重置、变基到别处、导出与比较共用。
struct RevisionComboBox: NSViewRepresentable {
    /// 键入与选择都即时写回绑定。
    @MainActor
    final class Coordinator: NSObject, NSComboBoxDelegate {
        /// 最新的绑定与候选。
        var parent: RevisionComboBox

        /// 最近一次已上屏并同步到绑定的文字，用于区分外部改写与输入法预编辑差异。
        var committedText: String

        /// 程序主动更新控件值时置位，屏蔽 AppKit 同步重入回调把旧组字文本反写回绑定。
        var isUpdatingProgrammatically = false

        /// 正在把用户输入写回 SwiftUI 绑定时置位，屏蔽变更前通知触发的同步重入刷新覆盖当前输入。
        var isSyncingToBinding = false

        /// 保存初始绑定。
        init(_ parent: RevisionComboBox) {
            self.parent = parent
            committedText = parent.text
        }

        /// 键入的文字写回绑定；输入法组字期间与程序主动同步期间不写回。
        func controlTextDidChange(_ notification: Notification) {
            guard !isUpdatingProgrammatically, let box = notification.object as? NSComboBox else {
                return
            }

            if let editor = box.currentEditor() as? NSTextView, editor.hasMarkedText() {
                return
            }

            syncCommittedText(box.stringValue)
        }

        /// 打开下拉列表前丢弃未上屏组字并恢复已确认文本，避免交互选择或取消弹窗时带出废弃组字。
        func comboBoxWillPopUp(_ notification: Notification) {
            guard !isUpdatingProgrammatically, let box = notification.object as? NSComboBox else {
                return
            }

            discardMarkedText(in: box, replacingWith: committedText)
        }

        /// 下拉列表关闭时同步最终控件值，覆盖重选当前索引时不派发选中变化通知的路径。
        func comboBoxWillDismiss(_ notification: Notification) {
            guard !isUpdatingProgrammatically, let box = notification.object as? NSComboBox else {
                return
            }

            if let editor = box.currentEditor() as? NSTextView, editor.hasMarkedText() {
                return
            }

            let current = box.stringValue

            if current != committedText {
                syncCommittedText(current)
            }
        }

        /// 从下拉列表选中的候选写回绑定；通知早于输入框的更新，直接取所选的候选。
        func comboBoxSelectionDidChange(_ notification: Notification) {
            guard
                !isUpdatingProgrammatically,
                let box = notification.object as? NSComboBox,
                let value = box.objectValueOfSelectedItem as? String
            else { return }

            discardMarkedText(in: box, replacingWith: value)
            syncCommittedText(value)
        }

        /// 在程序更新屏障内退出字段编辑器组字态并收敛控件文本，屏蔽旧组字 `unmarkText()` 派发的同步回调。
        func discardMarkedText(in box: NSComboBox, replacingWith replacement: String) {
            guard let editor = box.currentEditor() as? NSTextView, editor.hasMarkedText() else {
                return
            }

            isUpdatingProgrammatically = true
            defer { isUpdatingProgrammatically = false }

            editor.inputContext?.discardMarkedText()
            editor.unmarkText()
            box.stringValue = replacement
        }

        /// 在绑定写回屏障内更新已确认文本并同步至 SwiftUI 绑定。
        func syncCommittedText(_ value: String) {
            committedText = value
            isSyncingToBinding = true
            parent.text = value
            isSyncingToBinding = false
        }
    }

    /// 输入框里的版本。
    @Binding
    var text: String

    /// 下拉列表里的引用名。
    let items: [String]

    /// 读屏使用的名称。
    let label: String

    /// 下拉列表一次显示的项数。
    var visibleItems = 5

    /// 键入时按候选自动补全；检出版本照此补全。
    var completes = false

    /// 键入与选择的桥接。
    func makeCoordinator() -> Coordinator { Coordinator(self) }

    /// 可编辑的组合框：下拉列表默认一次显示 5 项、行高 18 pt，默认键入时不自动补全。
    func makeNSView(context: Context) -> NSComboBox {
        let coordinator = context.coordinator
        let box = MarkedTextComboBox()
        box.font = .systemFont(ofSize: 13)
        box.numberOfVisibleItems = visibleItems
        box.completes = completes
        box.itemHeight = 18
        box.intercellSpacing = NSSize(width: 17, height: 0)
        box.stringValue = text
        box.delegate = coordinator

        box.onWillSelectItem = { [weak coordinator, weak box] target in
            guard let coordinator, let box else { return }

            coordinator.discardMarkedText(in: box, replacingWith: target)
        }

        box.onDidSelectItem = { [weak coordinator] target in
            guard let coordinator, !coordinator.isUpdatingProgrammatically else { return }

            if target != coordinator.committedText {
                coordinator.syncCommittedText(target)
            }
        }

        return box
    }

    /// 候选或绑定变化时同步到控件；组字期间保留未上屏预编辑，外部改写时屏蔽重入通知再收敛覆盖。
    func updateNSView(_ box: NSComboBox, context: Context) {
        let coordinator = context.coordinator
        coordinator.parent = self
        box.setAccessibilityLabel(label)

        if box.objectValues as? [String] != items {
            box.removeAllItems()
            box.addItems(withObjectValues: items)
        }

        guard !coordinator.isSyncingToBinding else {
            return
        }

        let editor = box.currentEditor() as? NSTextView
        let hasMarkedText = editor?.hasMarkedText() ?? false
        let currentText = editor?.string ?? box.stringValue
        let externalChange = text != coordinator.committedText

        guard externalChange || (!hasMarkedText && currentText != text) else {
            return
        }

        coordinator.isUpdatingProgrammatically = true
        defer { coordinator.isUpdatingProgrammatically = false }

        coordinator.committedText = text

        if let editor, hasMarkedText {
            editor.inputContext?.discardMarkedText()
            editor.unmarkText()
        }

        let latestText = (box.currentEditor() as? NSTextView)?.string ?? box.stringValue

        if box.stringValue != text || latestText != text {
            box.stringValue = text
        }
    }
}

// MARK: - MarkedTextComboBox

/// 在切换或重选下拉项前拦截组字态的组合框子类，避免 AppKit 在同一索引重选时绕过选中通知并派发旧组字回调。
private final class MarkedTextComboBox: NSComboBox {
    /// 选中有效下拉项前回调，参数为命中的候选项文本。
    var onWillSelectItem: ((String) -> Void)?

    /// 选中有效下拉项后回调，参数为命中的候选项文本。
    var onDidSelectItem: ((String) -> Void)?

    /// 按索引选中候选项；仅在索引命中有效候选时清理未上屏组字并同步，越界时直接交给系统处理。
    override func selectItem(at index: Int) {
        guard index >= 0, index < numberOfItems, let target = itemObjectValue(at: index) as? String else {
            super.selectItem(at: index)

            return
        }

        onWillSelectItem?(target)
        super.selectItem(at: index)

        onDidSelectItem?(target)
    }

    /// 按对象值选中候选项；仅在候选列表命中时清理未上屏组字并同步，未命中时直接交给系统处理。
    override func selectItem(withObjectValue object: Any?) {
        guard let object, indexOfItem(withObjectValue: object) != NSNotFound, let target = object as? String else {
            super.selectItem(withObjectValue: object)

            return
        }

        onWillSelectItem?(target)
        super.selectItem(withObjectValue: object)

        onDidSelectItem?(target)
    }
}
