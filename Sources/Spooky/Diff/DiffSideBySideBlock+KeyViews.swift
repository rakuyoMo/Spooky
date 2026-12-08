import AppKit

extension DiffSideBySideBlock {
    /// 块的下一项交给第一块的左栏行号栏；窗口或外层设来的下一项记作块之后原有的顺序，接在最后一栏的行号栏之后。
    override var nextKeyView: NSView? {
        get { super.nextKeyView }
        set {
            followingKeyView = newValue
            linkKeyViews()
        }
    }

    /// 把 Tab 的焦点顺序接成：各块依次左栏、右栏的行号栏，然后回到块之后原有的顺序。
    ///
    /// 两栏的行号栏按块的顺序交替，不按它们在窗口里的位置排。
    func linkKeyViews() {
        let gutters = zip(old.panes, new.panes).flatMap { [$0.gutter, $1.gutter] }

        // 从块进来先到第一块的左栏；Shift-Tab 从第一个行号栏经块回到块之前的一项
        super.nextKeyView = gutters.first ?? followingKeyView

        // 行号栏首尾相接，最后一个接回块之后的一项，Shift-Tab 从那一项回到最后一个行号栏
        for (gutter, next) in zip(gutters, gutters.dropFirst()) {
            gutter.nextKeyView = next
        }

        gutters.last?.nextKeyView = followingKeyView
    }
}
