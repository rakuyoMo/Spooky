import AppKit

extension DiffSideBySideBlock {
    /// 块里参与 Tab 的各项，按画面的顺序排：各块从上到下，一块之内从左到右依次是旧版文字区、旧版行号栏、新版行号栏、新版文字区。
    ///
    /// 窗口按视图层级排焦点顺序，会先走完左栏再走右栏；两栏的文字区与行号栏按这里的顺序前进、后退。
    private var keyViews: [NSView] {
        zip(old.panes, new.panes).flatMap { [$0.document, $0.gutter, $1.gutter, $1.document] }
    }

    /// 块里一项之后第一个能接收焦点的项，Tab 按它前进。
    ///
    /// - Returns: 块里之后没有能接收焦点的项时，取承载块的外层视图之后的焦点，与单栏最后一块之后去的地方相同。
    func nextValidKeyView(after view: NSView) -> NSView? {
        let views = keyViews

        guard let index = views.firstIndex(of: view) else { return nil }

        return views[(index + 1)...].first(where: \.canBecomeKeyView) ?? superview?.nextValidKeyView
    }

    /// 块里一项之前第一个能接收焦点的项，Shift-Tab 按它后退。
    ///
    /// - Returns: 块里之前没有能接收焦点的项时为 nil。
    func previousValidKeyView(before view: NSView) -> NSView? {
        let views = keyViews

        guard let index = views.firstIndex(of: view) else { return nil }

        return views[..<index].last(where: \.canBecomeKeyView)
    }
}
