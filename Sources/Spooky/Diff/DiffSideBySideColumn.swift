import AppKit
import SpookyDomain
import SpookyMacAdapters

// MARK: - DiffSideBySideColumn

/// 两栏里的一栏：从上往下叠放各块在这一侧的正文，相邻两块之间是折叠行。
///
/// 子视图按栏内的位置摆放，整栏裁在块内；同步滚动时只改栏的 bounds 原点，内容整体平移。
final class DiffSideBySideColumn: NSView {
    /// 栏内的一个位置，用块里的行来记：重新折行之后仍指着同一行的同一处。
    struct Mark {
        /// 所在的一栏。
        let side: DiffSideBySideRow.Side

        /// 叠放顺序里的第几项：偶数项是块，奇数项是折叠行。
        let item: Int

        /// 块里的第几个显示行；折叠行为 0。
        let row: Int

        /// 在这一行里的位置占行高的比例。
        let fraction: CGFloat

        /// 锚线离视口顶的距离。
        let line: CGFloat
    }

    /// 本栏所在的一侧。
    let side: DiffSideBySideRow.Side

    /// 各块在这一侧的正文。
    private(set) var panes: [DiffHunkTextContainer] = []

    /// 相邻两块之间的折叠行。
    private(set) var folds: [DiffFoldRowView] = []

    /// 还没有排版的块在这一栏里各段的估计高度，键是块序号；排好之后移除，改用实际排版。
    var estimates: [Int: [Double]] = [:]

    /// 按叠放顺序排列的块与折叠行：块、折叠行、块……
    private var items: [NSView] {
        var result: [NSView] = []

        for (index, pane) in panes.enumerated() {
            result.append(pane)

            if folds.indices.contains(index) {
                result.append(folds[index])
            }
        }

        return result
    }

    /// 与文字区一致的自上而下坐标。
    override var isFlipped: Bool { true }

    /// 建立一栏。
    ///
    /// - Parameter side: 本栏所在的一侧，旧版一栏镜像。
    init(side: DiffSideBySideRow.Side) {
        self.side = side

        super.init(frame: .zero)

        clipsToBounds = true
    }

    /// 一栏仅从代码构造。
    @available(*, unavailable)
    required init?(coder _: NSCoder) { fatalError("两栏的一栏仅从代码构造") }

    /// 增删各块的正文与折叠行，让块数与补丁一致；留下的视图复用。
    func resize(to count: Int) {
        while panes.count > count {
            panes.removeLast().removeFromSuperview()
        }

        while folds.count > max(0, count - 1) {
            folds.removeLast().removeFromSuperview()
        }

        estimates = estimates.filter { $0.key < count }

        while panes.count < count {
            panes.append(makePane())
        }

        while folds.count < count - 1 {
            folds.append(makeFold())
        }
    }

    /// 在第 `index` 块的位置插入一块的正文，后面跟一行折叠行；原来从这里起的各块与估高往后挪一位。
    func insert(at index: Int) {
        panes.insert(makePane(), at: index)
        folds.insert(makeFold(), at: index)

        estimates = Dictionary(uniqueKeysWithValues: estimates.map { ($0.key < index ? $0.key : $0.key + 1, $0.value) })
    }

    /// 一块在这一栏里各段的高度，按 `DiffTextContent.segments` 的顺序；这一侧没有行的段为 0。
    ///
    /// 还没有排版的块取估计高度。
    func segmentHeights(of index: Int) -> [Double] {
        if let estimate = estimates[index] {
            return estimate
        }

        return panes[index].segmentSpans().map { Double($0.bottom - $0.top) }
    }

    /// 从上往下叠放各块与折叠行：块高到最后一行的底边为止，不含 TextKit 末尾的空片段；还没有排版的块取估计高度，隐藏的折叠行高度为 0。
    func stack(foldHeight: CGFloat) {
        var top: CGFloat = 0

        for (index, pane) in panes.enumerated() {
            let height = estimates[index].map { CGFloat($0.reduce(0, +)) }
                ?? pane.textLayout?.rows.last?.rect.maxY
                ?? 0

            pane.frame = CGRect(x: 0, y: top, width: bounds.width, height: height)
            top += height

            guard folds.indices.contains(index) else { continue }

            // 隐藏的折叠行不占高度：两块紧挨着
            let rowHeight = folds[index].isHidden ? 0 : foldHeight

            folds[index].frame = CGRect(x: 0, y: top, width: bounds.width, height: rowHeight)
            top += rowHeight
        }
    }

    /// 栏内的位置记成块里的行，排版变了也能找回。
    ///
    /// - Parameters:
    ///   - position: 从栏顶起的位置。
    ///   - line: 锚线离视口顶的距离，原样记下。
    func mark(at position: CGFloat, line: CGFloat) -> Mark? {
        let items = items

        guard let item = items.lastIndex(where: { $0.frame.minY <= position }) else { return nil }

        let view = items[item]
        let local = position - view.frame.minY

        // 折叠行没有可以重新折行的内容，按它的高度记比例
        guard let pane = view as? DiffHunkTextContainer else {
            return Mark(side: side, item: item, row: 0, fraction: local / max(1, view.frame.height), line: line)
        }

        // 内容换过、还没有排版的块找不回原来的行；估高的块留着的是旧的排版，同样不用
        guard
            estimates[item / 2] == nil,
            let row = pane.textLayout?.row(at: CGPoint(x: 0, y: local))
        else { return nil }

        return Mark(
            side: side,
            item: item,
            row: row.index,
            fraction: (local - row.rect.minY) / max(1, row.rect.height),
            line: line
        )
    }

    /// 按当前排版找回记下的位置，换成从栏顶起的位置。
    func position(of mark: Mark) -> CGFloat? {
        let index = mark.item / 2

        // 奇数项是折叠行
        guard mark.item.isMultiple(of: 2) else {
            guard folds.indices.contains(index) else { return nil }

            let fold = folds[index].frame
            return fold.minY + mark.fraction * fold.height
        }

        guard
            panes.indices.contains(index),
            estimates[index] == nil,
            let rows = panes[index].textLayout?.rows,
            rows.indices.contains(mark.row)
        else { return nil }

        let rect = rows[mark.row].rect
        return panes[index].frame.minY + rect.minY + mark.fraction * rect.height
    }

    /// 建立一块的正文，放进本栏。
    private func makePane() -> DiffHunkTextContainer {
        let pane = DiffHunkTextContainer()

        // 两栏的文本区与行号栏各带旧版、新版的辅助功能标签，VoiceOver 靠它分清左右
        let label = AppLocalization.text(side == .old ? "diff.old" : "diff.new")
        pane.document.setAccessibilityLabel(label)
        pane.gutter.setAccessibilityLabel(label)

        // 每个文本区都接收任何视图的 frame 变化通知，一栏里有几百块时，叠放与排版每挪动一个视图都要通知全部文本区；
        // 栏里的视图没有谁监听它们的 frame，不发这个通知
        for view in [pane, pane.document, pane.gutter] {
            view.postsFrameChangedNotifications = false
        }

        addSubview(pane)

        return pane
    }

    /// 建立一行折叠行，放进本栏。
    private func makeFold() -> DiffFoldRowView {
        let fold = DiffFoldRowView(side: side)
        fold.postsFrameChangedNotifications = false

        addSubview(fold)

        return fold
    }
}
