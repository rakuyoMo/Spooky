import Testing

@testable import SpookyDomain

// MARK: - ChangesetFileSelectionTests

/// 变更集键盘移动只在目标行没有完整露出时滚动，并按方向与展开状态选择锚点。
struct ChangesetFileSelectionTests {
    /// 完整可见不滚动，部分可见按方向贴边，向下进入展开行时贴到顶部。
    @Test("变更集键盘移动保留可见与展开边界")
    func scrollTargetPreservesVisibilityRules() {
        var selection = ChangesetFileSelection()
        selection.click("b.txt", extending: false, toggling: false, order: ["a.txt", "b.txt", "c.txt"])

        #expect(
            selection.scrollTarget(
                movingDown: true,
                visible: ["b.txt"],
                expanded: []
            ) == nil
        )

        #expect(
            !(selection.scrollTarget(
                movingDown: true,
                visible: [],
                expanded: []
            )?.alignsTop ?? true)
        )

        #expect(
            selection.scrollTarget(
                movingDown: false,
                visible: [],
                expanded: []
            )?.alignsTop ?? false
        )

        #expect(
            selection.scrollTarget(
                movingDown: true,
                visible: [],
                expanded: ["b.txt"]
            )?.alignsTop ?? false
        )
    }
}
