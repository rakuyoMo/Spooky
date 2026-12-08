import AppKit

extension DiffGutterView {
    /// 上下文也记录按下位置，以便拖动经过可选行时确定方向；行号栏自己不成为第一响应者，键盘焦点交给 Diff 的正文。
    override func mouseDown(with event: NSEvent) {
        guard
            enabled,
            !readOnly,
            let row = owner?.textLayout?.row(at: convert(event.locationInWindow, from: nil)),
            let position = position(atRow: row.index)
        else {
            return
        }

        // 焦点不在 Diff 正文时交给本块正文，之后按 ↓ 滚动 Diff；已在正文时不动，文字选区保持活跃
        if let document = owner?.document, !(window?.firstResponder is DiffTextDocumentView) {
            window?.makeFirstResponder(document)
        }

        // 两栏里 ⇧ 点到另一块时按普通点选处理：范围的起点只在上一次按下的那一块里
        let block = owner?.sideBySideBlock
        let sameHunk = block?.pressedSelection.map { $0 === selection } ?? true
        block?.pressedSelection = selection

        // 两栏里把本栏所在的一侧一并交给模型，扩选与随后的拖动按这一栏取范围
        selection.begin(
            at: position,
            extending: event.modifierFlags.contains(.shift) && sameHunk,
            side: side
        )

        if let id = selectableID(atRow: row.index) { focus(id) }

        selectionChanged()
    }

    /// 拖动只在本块实际行矩形内处理，不跨到相邻块或末尾空片段。
    override func mouseDragged(with event: NSEvent) {
        guard
            enabled,
            !readOnly,
            let row = owner?.textLayout?.row(at: convert(event.locationInWindow, from: nil)),
            let position = position(atRow: row.index)
        else {
            return
        }

        selection.drag(to: position)
        selectionChanged()
    }

    /// 鼠标松开才发布按钮计数。
    override func mouseUp(with _: NSEvent) {
        guard enabled, !readOnly else { return }

        selection.end()
        selectionChanged()
    }

    /// Tab 按原生焦点链离开，方向键与 Space 在行号栏内操作。
    override func keyDown(with event: NSEvent) {
        switch event.keyCode {
        case 125: moveFocus(by: 1)

        case 126: moveFocus(by: -1)

        case 49:
            if let focusedID { select(focusedID) }

        case 48:
            if event.modifierFlags.contains(.shift) {
                window?.selectPreviousKeyView(self)
            } else {
                window?.selectNextKeyView(self)
            }

        default: super.keyDown(with: event)
        }
    }

    /// 手形只覆盖可操作行号格，折行与提示复用真实行矩形。
    override func resetCursorRects() {
        guard enabled, !readOnly, let layout = owner?.textLayout else { return }

        for row in layout.rows where selectableID(atRow: row.index) != nil {
            addCursorRect(
                CGRect(x: 0, y: row.rect.minY, width: bounds.width, height: row.rect.height),
                cursor: .pointingHand
            )
        }
    }
}
